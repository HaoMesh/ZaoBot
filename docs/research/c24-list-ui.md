# C24 列表/表格 UI 调研

日期：2026-12-05 · 只读公开仓库源码，未登录、未运行参考项目。
参考：1Panel、Coolify、Dokploy、Komodo、Dockge、CasaOS、Beszel、Portainer、Cockpit。
ZaoBot 基线：React 19 + Tailwind v4 + shadcn/ui；`DataTable` 行高 36 / 表头 32、首列 sticky、桌面不横向滚动、窄屏内部滚动；设计系统要求「宽屏不许退步」。

## 1. 横向对照

| 项目 | 技术栈 | 表头 | 行高/密度 | 外框 | 操作列 | 窄屏 |
|---|---|---|---|---|---|---|
| 1Panel | Vue + Element Plus | 50px，15px 粗体，`#fafafa`，**全部居中** | 52px，全部居中 | 无卡片，表格撑满内容区 | 文字按钮 + 悬浮更多菜单；ComplexTable 卡片模式 | <640 切 1 列卡片；分页 <520 隐藏 sizes/jumper |
| Coolify | Laravel + Tailwind | `uppercase`，`px-3 py-3.5`，`text-neutral-500` | `td px-3 py-4`，首列加粗；约 52px | `rounded-xl border shadow-sm`，行间仅 `divide-y` | `icon-button size-7` + 行尾 `...` 菜单 | 工具条 `flex-col sm:flex-row`；网格表 `min-w-[480px]` 横向滚动 |
| Dokploy | Next.js + shadcn/ui | `h-12 px-4`，muted | `p-4`，约 56px | 项目页是卡片网格；审计表 `rounded-md border` | 行尾下拉；项目卡右上角 `...` | 卡片网格 `auto-fill minmax(300px,1fr)` |
| Komodo | React + Mantine + mogh_ui DataTable | 排序按钮式表头 | 中等，可切 stats/standard | 工具条 + 表 + 分页 | 行选择 + 批量执行；资源页少量行内操作 | 分页按需出现；批量选择 |
| Dockge | Vue + Bootstrap | 移动端 `thead` 隐藏 | 列表项 52px，圆角 10 | 列表项 hover 变色，无表格式边框 | 行内 action 图标 | <550 表格变块状卡片（反例） |
| CasaOS | Vue + Bulma | 文件表有表头，移动隐藏列 | 文件行较松 | 卡片/列表两种 | 右键/悬浮 action | 移动只留名称，日期并入名称格 |
| Beszel | React + shadcn/ui + TanStack | `h-12 px-4`，`bg-table-header`，**sticky top-0** | 计算 56/60px，`p-4` | 工具条 + `rounded-md border` 表 | 行尾图标 + 状态点；表格/网格切换 | <1024 默认网格；容器查询分页 |
| Portainer | React + TanStack | 设置菜单、列显隐、筛选 | `tr height: 50px` | 工具条 `p-5`，卡片圆角 12，页脚含选择计数 | 批量 + 页脚计数 | Bootstrap 响应式，列显隐 |
| Cockpit | React + PatternFly | PatternFly 标准 | `padding: .5rem` | 面板 + 表 | 行内按钮组右对齐 | 横向滚动，无卡片化 |

## 2. 六个维度

### 2.1 页面骨架

- 主流结构是「页头（标题 + 一句说明 + 右侧主/次动作）→ 一张卡片 → 卡内工具条（搜索/筛选 + 计数 + 刷新）→ 表格贴边 → 页脚（计数 + 分页）」。
- Coolify 服务器页：页头 `mb-5 flex ... justify-between`，工具条 `mb-4`，表容器 `overflow-x-auto rounded-xl border bg-white shadow-sm`。
- Portainer：`toolBar` 内边距 20px，标题 16px；页脚左边选择计数、右边每页条数与分页。
- 计数放表标题同行、用 `text-xs text-ink-3`（ZaoBot 证书页已是此写法），不要单独一行。
- 表格卡片 `py-0`，卡内不再套第二层边框；表格自身不要外边框。当前 ZaoBot `Card` 有 `border + shadow`，`Table` 再给行边框是对的，但不要给表再包一层 `border rounded`。

### 2.2 行与列

- 表头：Coolify `uppercase` + 11–12px muted；Beszel `h-12 px-4 font-medium text-muted-foreground`；Portainer 12px 筛选入口。**中文不要全大写**（设计系统亦禁止），用 12px/600 `text-ink-2` + `bg-muted/60` 或透明底。
- 行高：50–60px 是多数 SaaS 的舒适值；ZaoBot 的 36px 属于高密度运维表，合理，但**双行单元格（证书到期、名称+副标题）在 36px 内会挤**，应允许该页 40–44px。
- 行分隔：只保留一条 hairline（Coolify `divide-y`，Beszel `border-border/60`），最后一行去掉；不要「卡片边框 + 表头边框 + 每行边框 + 单元格竖线」叠加。
- 数字：统一 `num`/`tabular-nums` 右对齐（ZaoBot 已有 `.num`）。
- 时间：主行绝对时间，副行相对/剩余天数；hover `title` 给完整时间。ZaoBot 证书页的「日期 + 剩余天数」是正确方向，但 11px 副行需要 40px 行高。
- 长文本：`truncate + title`；ZaoBot 的列语义已经完整，保持。补充：首列名称与副标题用 `min-w-0`、`block truncate`，不要用 `whitespace-normal` 撑高行。
- 状态：Beszel/Coolify 用 8px 圆点 + 文本，比整块彩色 Badge 更安静；ZaoBot 的 `StatusLamp` 已符合，表格中优先 Lamp + 文字，Badge 只用于「允许/拒绝」「受保护」这类类别。

### 2.3 操作区

- 主流是「0–1 个高频图标动作 + `...` 更多菜单」，图标按钮 28–32px（Coolify `size-7`，Beszel 行尾 `gap-1`）。
- 危险操作放菜单最后，前置分隔线（Coolify `DropdownMenuSeparator`；ZaoBot `container-actions.tsx` 已是此模式）。
- 行尾文字按钮最多一个；ZaoBot 证书页并排「校验 / 续期 / 删除」三个文字按钮会显著挤占列宽，应改为图标 + tooltip 或收进菜单。
- 批量选择只在确有批量动作时出现（Komodo/Portainer）；不要为了好看加复选框。
- 点击目标：桌面 28–32px，触摸 <960px 升到 36–40px（ZaoBot 已有 `max-[959px]:h-10` 规则）。

### 2.4 空态 / 加载 / 错误

- 空态四件套：图标、标题、一句说明、一个主操作（CasaOS/Coolify/Beszel 一致）。表内空态用 `min-h-52`（Coolify）或 `h-37`（Beszel），不要只留 64px 一行字。
- 表格内空态不要虚线边框套虚线边框：ZaoBot `EmptyState` 自带 `border-dashed`，放进表内时应传 `border-0 bg-transparent`（审计页已这么做）。
- 骨架：按列宽给不同宽度条（Coolify `w-3/5/w-2/5/w-1/2` 轮换，6 行），比 5 条等宽 `h-8` 更像真实表格。
- 错误：表上方 Alert + 重试，保留旧数据并标 `aria-busy`（ZaoBot `ResourceView` 已符合）。

### 2.5 窄屏

- 运维表格应「横向滚动 + 首列 sticky」，不做卡片堆叠：堆叠后无法纵向比较同列，Dockge 的移动块状表就是反例。
- 但要有列优先级：<640px 隐藏「备注/指纹/来源」等低优列，把次要信息并入首列副行（CasaOS 文件列表做法）；不要靠 `display:none` 随机隐藏。
- 滚动提示：右缘 12–16px 渐隐（ZaoBot 页签已有同款 `mask-image` 做法），提示还有列。
- 分页：1Panel <520px 只留 `total, prev, pager, next`；Coolify 页脚 `min-h-11`，计数 `tabular-nums`，按钮 `size-7`。ZaoBot 审计页的「上一页/下一页」文字按钮可改为图标 + `aria-label`，窄屏更省宽。

### 2.6 反例（显得廉价/拥挤）

- 双边框/三层边框：卡片 border + 表格 border + 每行 border + 单元格竖线。
- 斑马纹 + 每行 hover + 每行分割线同时存在。
- 所有列等宽（`table-fixed` 且每列 `w-[x%]`），长名称和短状态一样宽。
- 全部列居中（1Panel），数字与文本失去扫描基线。
- 表头全大写（中文无效，英文也容易变成「标签墙」）。
- 每行 2–3 个文字按钮；按钮文字比数据还长。
- 每行卡片投影/悬浮上浮；表格不是营销卡片。
- 50–60px 行高做默认密度，一屏只能看 8 行。
- 为了「响应式」在窄屏把表格拆成卡片。

## 3. 对 ZaoBot 的 5 条改造建议（收益/成本排序）

### 建议 1（收益高 / 成本低）：统一列表页骨架，卡内只留一条工具条和一条页脚

- 所有列表页统一：`PageHeader`（标题 + 说明 + 右侧动作）→ `Card className="gap-0 py-0"` → 工具条 `flex min-h-11 flex-wrap items-center justify-between gap-2 border-b px-4 py-2`（左：标题 + `text-xs text-ink-3` 计数；右：搜索/筛选/刷新）→ `DataTable` 贴边 → 页脚 `flex min-h-11 items-center justify-between border-t px-4 text-xs text-ink-3`（左：`N 条` / 选中数；右：分页）。
- 把证书页、防火墙页、审计页三种写法收敛成同一套；工具条不再放在卡片外。
- 表格不再包第二层 `border rounded`；`Card` 的 `border + shadow` 是唯一外框。
- 参考：Coolify `resources/views/livewire/server/index.blade.php`、Portainer `datatables/datatable.css` 的 `.toolBar/.footer`。

### 建议 2（收益高 / 成本中）：行操作收敛为「一个主操作 + More 菜单」

- `DataTable` 增加 `actions` 列约定：最多 1 个 `size="icon-sm"`（28px）高频动作，其余进 `DropdownMenu`（`modal={false}`，Strict CSP 要求），危险项最后并加 `DropdownMenuSeparator`。
- 证书页「校验 / 续期 / 删除」改为：校验（图标）+ `...`（续期、删除）；容器页已有 `container-actions.tsx`，抽成通用 `RowActions`。
- 图标按钮必须有 `aria-label` + `title`；禁用原因写 `title`，不要只灰掉。
- 操作列宽度从 168px 降到 72–88px，把省下的宽度还给名称/域名列。
- 参考：Coolify `components/table/row-actions.blade.php`、`.icon-button size-7`；Beszel `systems-table-columns.tsx` 的 `actions` 单元格。

### 建议 3（收益高 / 成本低）：表头与行只保留一层视觉分隔，补 hover/选中/最后一行

- 表头：保持 32px 或升到 36px，`bg-muted/60` 或透明，`text-xs font-semibold text-ink-2`，**不做全大写**；`border-b` 只一条。
- 行：`border-b border-border/60`，`last:border-0`；hover `bg-muted/40`；选中 `data-[state=selected]:bg-muted`（shadcn 已有，补上实际选择态）。
- 去掉表格自身外框和单元格竖线；不要斑马纹。
- 长列表可加 `thead sticky top-0 z-[2] bg-card`，但必须先让表体在卡片内滚动（当前是页面滚动，直接 sticky 会贴到视口顶部被应用顶栏遮住）——此项作为可选，不做也不算退步。
- 参考：Beszel `ui/table.tsx`（`bg-table-header border-b border-border/50`，行 `border-border/60 hover:bg-muted/40`）；Coolify `app.css` 的 `divide-y` + `tr td py-4`。

### 建议 4（收益中 / 成本低）：列语义再收紧——数字、时间、双行与状态

- 数字列一律 `num text-right`（已有）；时间列统一「绝对时间 + 次级相对时间」，并给 `title` 完整时间。
- 双行单元格所在表格允许 40px 行高（证书到期、名称+副标题）；单行表格保持 36px。不要为了双行把全站行高抬到 44/48。
- 首列主副行：主行 14px，副行 12px `text-ink-3`，`min-w-0` + `truncate`；副行不参与排序。
- 状态列优先 `StatusLamp` + 文字；Badge 只表达类别（允许/拒绝/受保护），不要每个状态都做成彩色块。
- 参考：Beszel `systems-table-columns.tsx`（状态点 8px、meter、`tabular-nums`）；Coolify 首列 `font-bold` + 次级信息。

### 建议 5（收益中 / 成本中）：空态/骨架/错误统一，并给窄屏列优先级（不做卡片化）

- 表内空态统一用 `EmptyState`，传 `border-0 bg-transparent`，`min-h-52`，图标 + 标题 + 说明 + 主操作；删除防火墙页的自定义小空态和审计页的临时写法。
- 骨架按列宽轮换（`w-3/5 / w-2/5 / w-1/2 / w-3/4`）6 行，替换 5 条等宽 `h-8`。
- 窄屏保持横向滚动 + 首列 sticky；新增列优先级：`priority: 'high' | 'low'`，<640px 隐藏低优列（备注、指纹、来源），把次要信息并入首列副行；右缘加 14px 渐隐提示。
- 分页只在 `rows > 50` 时出现；计数始终显示。窄屏分页按钮改图标 + `aria-label`。
- 参考：CasaOS `filebrowser/components/ListView.vue`（移动隐藏 Type/Date/Size，日期并入名称格）；Coolify `list-search-empty.blade.php`、`skeleton/table.blade.php`；1Panel `useResponsivePagination.ts`。

## 4. 不建议做

- **窄屏卡片化**：破坏同列比较；ZaoBot 设计系统已明确不做，维持。
- **全大写表头**：中文无效，英文也容易变成标签墙；Coolify 的做法不照搬。
- **斑马纹 + 全网格线 + 每行投影**：三者叠加必显廉价。
- **所有列等宽/全部居中**：1Panel 的 52px 居中表适合展示型页面，不适合运维扫描。
- **默认 50–60px 行高**：Dokploy/Beszel 面向 SaaS 舒适度，ZaoBot 一屏信息量优先，36px 默认 + 双行页 40px 即可。
- **每行 2–3 个文字按钮**：证书页现状，应改图标/菜单。
- **列显隐/密度切换作为默认功能**：Portainer/Beszel 有，但 ZaoBot 表格列数少，先不做；列多到 8 列以上再考虑。
- **表格虚拟滚动/分页全量铺开**：当前数据量小，先不做。

## 5. 参考链接

- 1Panel ComplexTable（表格/卡片双模式、卡片断点）：https://github.com/1Panel-dev/1Panel/blob/dev-v2/frontend/src/components/table/complex/ComplexTable.vue
- 1Panel 表格样式（50px 表头 / 52px 行 / 居中）：https://github.com/1Panel-dev/1Panel/blob/dev-v2/frontend/src/styles/element.scss
- 1Panel 响应式分页：https://github.com/1Panel-dev/1Panel/blob/dev-v2/frontend/src/components/table/complex/useResponsivePagination.ts
- Coolify 全局表格样式（divide-y、uppercase 表头、td py-4）：https://github.com/coollabsio/coolify/blob/main/resources/css/app.css
- Coolify 表格组件目录（toolbar / row-actions / pagination / skeleton）：https://github.com/coollabsio/coolify/tree/main/resources/views/components/table
- Coolify 服务器列表页：https://github.com/coollabsio/coolify/blob/main/resources/views/livewire/server/index.blade.php
- Dokploy shadcn Table（h-12 / p-4）：https://github.com/Dokploy/dokploy/blob/canary/apps/dokploy-next/components/ui/table.tsx
- Dokploy 审计 DataTable（分页/列显隐/空态）：https://github.com/Dokploy/dokploy/blob/canary/apps/dokploy-next/components/proprietary/audit-logs/data-table.tsx
- Komodo 资源列表壳（工具条 + 分页 + 批量）：https://github.com/mbecker20/komodo/blob/main/ui/src/resources/table.tsx
- Komodo 服务器表列：https://github.com/mbecker20/komodo/blob/main/ui/src/resources/server/table/standard.tsx
- Dockge 列表项（52px / 圆角 10 / hover）：https://github.com/louislam/dockge/blob/master/frontend/src/components/StackListItem.vue
- Dockge 移动端表格块状化（反例）：https://github.com/louislam/dockge/blob/master/frontend/src/styles/main.scss
- CasaOS App 卡片：https://github.com/IceWhaleTech/CasaOS-UI/blob/main/src/components/Apps/AppCard.vue
- CasaOS 文件列表（移动隐藏列）：https://github.com/IceWhaleTech/CasaOS-UI/blob/main/src/components/filebrowser/components/ListView.vue
- Beszel Table（sticky 表头 / 行 hover）：https://github.com/henrygd/beszel/blob/main/internal/site/src/components/ui/table.tsx
- Beszel Systems 表（表格/网格切换、56/60 行高、容器查询分页）：https://github.com/henrygd/beszel/blob/main/internal/site/src/components/systems-table/systems-table.tsx
- Beszel 列定义（状态点 / meter / tabular-nums）：https://github.com/henrygd/beszel/blob/main/internal/site/src/components/systems-table/systems-table-columns.tsx
- Beszel 分页：https://github.com/henrygd/beszel/blob/main/internal/site/src/components/ui/data-table-pagination.tsx
- Portainer DataTable 样式（50px 行 / 工具条 / 页脚）：https://github.com/portainer/portainer/blob/release/2.45/app/react/components/datatables/datatable.css
- Portainer 表标题：https://github.com/portainer/portainer/blob/release/2.45/app/react/components/datatables/TableTitle.tsx
- Cockpit ListingTable（PatternFly）：https://github.com/cockpit-project/cockpit/blob/main/pkg/lib/cockpit-components-table.tsx
