# C36-02：Docker 容器终端（前端）

> 状态：**待派发**（依赖 C36-01 后端完成并验收）。
> Cycle 36，2026-12-07。
> 范围：`web-next/src/pages/files/terminal.tsx`、`web-next/src/pages/files/terminal.test.tsx`、
> `web-next/src/pages/containers/{container-drawer,index,containers.test}.tsx`。
> **不得改** 后端、`lib/**`、共享组件尺寸；不部署。

## 0. 目标

把现有 `TerminalDialog` 扩展为可选容器模式：`containerName` 非空时连接
`/api/terminal/ws?container=<name>&cols=&rows=`（不带 `path`），标题显示「容器终端 · <name>」。
在 Docker 容器抽屉里给运行中的容器加「终端」入口。宿主文件页终端行为不变。

## 1. TerminalDialog

1. `TerminalDialogProps` 增加：
   - `containerName?: string | null`（避免与现有 DOM state `container` 重名）；
   - `title?: string`（可选；容器模式默认 `容器终端 · <name>`）。
2. effect 条件：`open && (containerName || cwd)`；容器模式不要求 cwd。
3. WS URL：
   - 容器模式：`url.searchParams.set('container', containerName)`，**不设 `path`**；
   - 宿主模式：保持 `path=cwd`。
4. 标题/描述：
   - `容器终端 · <name>`；描述写明「在运行中的容器内启动 `sh`；固定命令，不执行任意 exec」；
   - 宿主模式标题/描述保持原文案。
5. ready/exit/error 处理沿用现有；容器模式下服务端 ready 可能没有 `cwd`，组件不能因
   `cwd == null` 渲染失败；`shell` 显示 `sh` 或服务端值。
6. 挂载/关闭/resize/重连/WebGL 降级逻辑不变；容器模式关闭后不保留 state。
7. 测试 `terminal.test.tsx`：
   - 容器模式 WS URL 带 `container`、不带 `path`，cols/rows 仍带；
   - 宿主模式 URL 仍带 `path`，不带 `container`；
   - 容器模式标题/描述正确；cwd 为 null 也能打开；
   - WebSocket 关闭/错误文案沿用。

## 2. 容器页入口

1. `ContainerDrawer`：新增可选 prop `onTerminal?: (container: ContainerItem) => void`；
   在操作区（`ContainerActions` 或 drawer header actions）增加「终端」按钮：
   - 仅 `state === 'running'` 时可用；非运行状态 disabled + title「容器未运行」；
   - 与现有操作按钮一致，390 可换行、无横向溢出。
2. `containers/index.tsx`：
   - 增加 `terminal: ContainerItem | null` 状态；
   - 渲染 `<TerminalDialog open={terminal != null} cwd={null} containerName={terminal?.name ?? null}
     title={'容器终端 · ' + (terminal?.name ?? '')} onOpenChange={(open)=>{ if(!open) setTerminal(null) }} />`；
   - 用 `lazy`/现有方式加载 TerminalDialog，避免 containers 主 chunk 过大（文件页已 lazy）；
     chunk 命名或复用不强制，但不能破坏现有 CSP/WebGL 逻辑。
3. 测试 `containers.test.tsx`：
   - running 容器抽屉出现「终端」，点击后 TerminalDialog 打开且标题含容器名；
   - exited/paused 容器按钮禁用；
   - 关闭对话框后 state 清空；
   - 390 布局 class 断言（按钮可见/可换行）。

## 3. 验收

```bash
cd web-next
npx vitest run src/pages/files/terminal.test.tsx
npx vitest run src/pages/containers/containers.test.tsx
npm run build          # 产物写 crates/server/web/next
```

- C36-01 合入后：`python scripts/devbox.py build` + FRF 预览；用真实/明确夹具打开
  容器抽屉与终端对话框，截 1440/390 到 `dist/verify/c36-02/shots/`；量测无横向溢出、
  按钮可点、容量/错误文案正常。真开终端只连 FRF 测试容器，不碰生产。
- 不跑全量 npm/check/冒烟（C36-03 统一）；不部署。

## 4. 交回内容

改动文件、测试数量、build 入口、截图与量测、任何未达标项。
