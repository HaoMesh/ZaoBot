# 全站 shadcn/UI 控件统一验收

- 日期：2026-12-12
- 范围：把其余页面的原生 `<select>`、`<details>`、裸表格/文件 input 与原生 checkbox 统一到 shadcn 组件；新增 `NativeSelect`，保留原生 select 语义。
- 结论：**前端全量 2628 测试与标准构建通过；41 个页面/组件文件、78 处原生 select 已迁移；details/table/checkbox/file input 已替换；最终 release 28/28 E2E 通过。未部署、未 git 提交。**

## 统一内容

- 新增 `src/components/ui/native-select.tsx`：shadcn `NativeSelect` 源码，lucide `ChevronDownIcon`、仓库 `cn`；底层仍是原生 select，`selectOptions`/combobox/移动端选择器语义不变。
- 迁移 41 个文件、78 处原生 `<select>`（组件层 30、Bot/容器/数据库 17、系统/安全/设置/站点/定时/用户 31；有重叠文件按处数计）。
- `security/audit-tab.tsx`、`security/waf-settings.tsx` 的 `<details>/<summary>` → `Collapsible`（`forceMount` 保留收起时 DOM）。
- `settings/backup-section.tsx` 裸表格 → shadcn `Table` 系列。
- `pages/files/index.tsx` 隐藏文件 input → shadcn `Input`，保留 ref/accept/onChange/testid。
- `pages/databases/users.tsx` 原生 checkbox → shadcn `Checkbox`，保留 aria-label/checked/disabled/键盘行为。
- 保留原生 option/optgroup；未改请求、过滤、权限、数据库/容器/安全逻辑。

## 门禁

- 前端（FRF）：`tsc` 通过；116 文件 / 2628 测试通过；标准构建 **139 文件**，`index.html` sha1 `c67b584d…`。
- 浏览器目检：1440 Bot 编辑/数据库/用户/设置/SSH 与 375 数据库无横向溢出；NativeSelect 箭头、圆角、hover/focus 与现有 shadcn 控件一致。
- 最终 release（FRF）：`cargo build --release -p panel-cli` 225.4s，`panel 1.11.3` 20,483,624 B，sha256 `edd25917…5e3f`；内嵌上述前端构建产物。
- 真实 release E2E：**28/28 通过**（新增数据库/定时任务/用户页渲染检查；其余权限、Bot 管理、设备、账号/租约/云电脑检查同前；结束清理进程/端口/目录）。

## 残余

- mock API 缺数据库/用户/SSH 数据，部分页面只验证外壳；真实逻辑由既有定向测试覆盖。
- 复杂文件浏览器表格保留其专用实现（文件行包含拖选、上下文菜单、内联操作），未强改为通用 Table。
- 未部署、未 git 提交。
