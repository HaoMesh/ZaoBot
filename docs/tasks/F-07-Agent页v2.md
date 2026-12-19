# F-07 Agent 页 v2（聊天 + 会话 + 上下文 + 能力页）

> 依赖 F-01/F-03。功能对照 `crates/server/web/js/pages/agent/index.js`（1018 行）、`abilities.js`、
> `crates/server/web/js/app/agentDock.js`、`Dock.js` 与 `web-tests/page-agent*.test.js`（38 条）。
> **聊天界面用 shadcn 的聊天原语**（`MessageScroller` / `Message` / `Bubble` / `Trace` / `Attachment` / `Marker`），
> 不另做一套并行的 AI 组件。若 shadcn 注册表拉不到聊天原语，用 `npx shadcn@latest view @shadcn/<item>` 取源码手写并注明。

## 范围

1. **聊天**：
   - 流式回复：`POST /api/bot/chat`（SSE）；新协议（`session` 首帧、`delta`、`tool`、`done`）、
     旧协议回退（非流式）照 v1
   - 停止：`POST /api/bot/chat/{id}/cancel`；停止后半截文本保留并标「已停止」
   - 重试：重发上一条用户消息（界面不重复显示用户消息）
   - Markdown 渲染（表格/代码块/链接）；流式期间增量更新
   - 工具行：工具名、耗时、结果摘要；错误回填不中断；`Trace` 承载推理/工具/来源
   - 滚动：由 `MessageScroller` 负责（跟随、锚定、跳到最新），**不自己写 useStickToBottom**
   - 输入：Enter 发送 / Shift+Enter 换行；发送中禁用；错误就地显示与重试
   - 空会话欢迎语与快捷提示（照 v1）
2. **会话列表**：`GET /api/bot/sessions`、详情、删除；标题、时间、首条摘要；当前会话高亮；
   新会话；刷新后恢复（v1 行为）。
3. **上下文 chip**：`kind/id/label` 最多 2 个、同 kind 覆盖、切页清空、去重；发送时拼进请求（服务端拼 `<context>`）；
   站点详情页（F-04 的 context store）与容器/文件页（后续）接入。
4. **能力页**（`#/agent?tab=abilities`）：16 个工具分类、未归类醒目标红、五条硬边界逐条、
   「文件内容会发给模型服务」一句（ADR-016 决策九）、预算说明「下一次对话生效」。
5. **Agent 栏（Dock）**：与整页共用同一 store；`<960` 默认收起；快捷键 `a`；宽度与 v1 一致（≥960 展开 380px）；
   页面切换保留进行中的对话。
6. **三态 / 错误**：模型未配置、会话过期、SSE 断开、限流；各自文案与重试。

## 验收

```bash
cd web-next && npm run build && npm test        # 基线 + 本任务 >= 30 条，两次连跑
cd .. && node scripts/web-test.mjs              # 1904
cd .. && python scripts/devbox.py build
python scripts/smoke-agent.py --keep            # 376 / 0
```

- 浏览器证据 `dist/verify/f-07/`：流式（记录首次 delta 到完成的时间）、停止、重试、工具行、Markdown 表格、
  会话切换/删除、上下文 chip、能力页、Dock 开合、1440/1024/768/375、明暗；控制台 0 error / 0 CSP /
  0 外部域名；SSE 断开时界面不卡在「回答中」。
- **模型**：冒烟实例自带假模型（脚本里的 fake LLM），用它做流式；不要配真实外部模型，不要发真实请求到外网。
- 会话数据用冒烟实例的临时库；测完删会话，不留残留。

## 可改文件

```
web-next/src/pages/agent/**
web-next/src/components/**（聊天相关组件、dock）
web-next/src/lib/**（agent SSE、sessions、context store）
web-next/src/components/ui/**（聊天原语，按需 add/view）
web-next/src/**/*.test.*
web-next/src/App.tsx、src/lib/routes.ts（/agent 与 migrated；Dock 挂载）
dist/verify/f-07/**
```

不碰 `crates/**`、`scripts/**`、旧前端。

## 回复里说明

- 功能清单对照（聊天/会话/上下文/能力页/Dock 逐条）
- 用的聊天原语与 SSE 解析方式（EventSource vs fetch 流）
- 停止与重试的语义；半截文本如何标记
- 上下文拼装与 v1 的字节级一致性（服务端不变）
- 测试数、两次输出；四宽度与明暗量化；截图清单；冒烟/旧测试数字；未验证项、需裁决的事