# C12-01：Compose 项目卡片视图（可切换、记忆偏好）

> 状态：**待派发**。Cycle 12，2026-12-05。
> 范围：`web-next/src/pages/containers/sections.tsx`、`web-next/src/pages/containers/containers.test.tsx`。
> **纯前端布局/交互；不改后端、不部署。**

## 0. 设计来源（GitHub 调研）

- **Pangolin**（fosrl/pangolin）：资源支持 **grid / list 两种视图**，并记忆个人布局偏好。
- **Dokploy**（Dokploy/dokploy）与 **Coolify**（coollabsio/coolify）：以**项目卡片 + 状态**
  呈现部署单元，而不是只有密集表格。
- **CasaOS / Homarr**：卡片化资源入口，状态与元信息在卡片内直接可读。

本轮把这三类做法收敛到一个小的、只读的布局改进：给「容器 → Compose 项目」加
**列表 / 卡片** 切换，偏好存 `localStorage`；表格与动作行为不变。

## 1. 行为

`ComposeTab`（`sections.tsx`）：

- 新增 `view: 'list' | 'cards'`，初值读 `localStorage['zaobot.compose.view']`（异常/非法值回落 `'list'`）；
  切换时写回；键名固定。
- `SectionCard` 的 `actions` 区在「新建项目」旁加 `ToggleGroup`：
  - `aria-label="Compose 项目视图"`；两个 `ToggleGroupItem`：`list`（`ListIcon`，aria-label「列表视图」）、
    `cards`（`LayoutGridIcon`，aria-label「卡片视图」）。
- `list`：保持现有 `DataTable` 与 `ComposeActions` 完全不变。
- `cards`：渲染响应式网格
  `<div className="grid gap-3 p-4 sm:grid-cols-2 xl:grid-cols-3" aria-label="Compose 项目卡片">`，
  每个项目一张卡片：
  - 头部：项目名（mono、truncate、title）+ `StatusLamp`（`composeState`）；
  - 副行：`面板管理` / `外部项目` + `running_count/container_count 运行`；
  - 服务：最多 4 个 `Badge variant="neutral"`，更多显示 `+N`；无服务显示「无服务」；
  - 工作目录：mono、truncate、title；
  - 标记：外部 / 多配置文件 / 配置缺失 / 配置是软链（复用现有 helper 与文案）；
  - 底部：`查看容器` 按钮（`onView`）+ `ComposeActions`（operable 判定与表格一致）。
- 空态、筛选、`ResourceView` 骨架、动作回调均不变；卡片视图不改变任何写行为。

## 2. 测试（`containers.test.tsx`）

- 夹具用现有 `COMPOSE`；每个用例前清理 `zaobot.compose.view`，结束后恢复。
- 新增（≥ 4）：
  1. 默认列表视图：表格存在、卡片容器不渲染。
  2. 切到卡片视图：出现 `aria-label="Compose 项目卡片"`；项目名/状态/服务/运行计数可见；
     `查看容器` 与 `ComposeActions` 可点（至少点一次 `查看容器` 触发既有 onView 行为）。
  3. 偏好持久化：切到 cards 后卸载/重挂，仍为卡片视图；切回 list 后同样持久。
  4. localStorage 非法值/读写抛错：回落 list，不崩。
- 既有 Compose 表格/动作/空态断言不改；若「所有 ToggleGroup」类查询受影响，按 aria-label 精确查询。

## 3. 验收

```bash
cd web-next && npx vitest run src/pages/containers/containers.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

## 4. 硬约束

- 不改后端/接口/playbook；只改上述两个文件。
- 不新增依赖；无内联 style/外链；复用现有 Badge/StatusLamp/ToggleGroup/ComposeActions。
- 390 不横向溢出；卡片网格在窄屏单列。
- 表格视图与动作语义保持逐字不变。
