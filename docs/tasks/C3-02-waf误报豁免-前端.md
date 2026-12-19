# C3-02：WAF 误报豁免（前端表单 + 接口接线）

> 状态：**待派发**。Cycle 3，2026-12-04。
> 依赖：**C3-01 已完成并通过审查**（后端已导出 `UriExemption` / `UriMatch` 并生成 `$waf_exempt` map）。
> 范围：`web-next/src/lib/waf.ts`、`web-next/src/pages/security/waf-settings.tsx`、
> `web-next/src/pages/security/waf.test.tsx`；另允许在 `crates/server/src/routes_waf.rs`
> 的 `mod tests` 里**只增测试**（不改任何 handler 逻辑）。
> **不部署生产**。

## 0. 一句话

在 WAF 设置页加一张「误报豁免」卡片：按「站点 + 路径（精确/前缀）」列出豁免，
随现有「保存 / 保存并应用」一次性提交；不新增接口、不新增写路径。

## 1. JSON 契约（与 C3-01 逐字一致，不许改名）

```json
"exempt_uris": [
  { "host": "example.com", "path": "/api/webhook", "match_kind": "prefix" },
  { "host": "", "path": "/healthz", "match_kind": "exact" }
]
```

- `host`：空串 = 所有站点；否则小写域名。
- `path`：以 `/` 开头，按 nginx `$uri` 匹配（不含查询串）。
- `match_kind`：`"exact" | "prefix"`。

## 2. `web-next/src/lib/waf.ts`

### 2.1 类型

```ts
export type WafUriMatch = 'exact' | 'prefix'

export interface WafUriExemption {
  host?: string
  path?: string
  match_kind?: string
}

export interface WafExemptionForm {
  host: string
  path: string
  match_kind: WafUriMatch
}

export const WAF_MAX_EXEMPTIONS = 50
```

- `WafSettingsPayload` 增加**必填** `exempt_uris: Array<{ host: string; path: string; match_kind: WafUriMatch }>`。
- `WafSettings` 增加**可选** `exempt_uris?: WafUriExemption[]`。
- `WafForm` 增加 `exemptions: WafExemptionForm[]`。

### 2.2 转换

- `defaultWafSettings()`：`exemptions: []`。
- `wafFormFromSettings()`：`Array.isArray(src.exempt_uris)` 才映射，否则 `[]`；每条
  `host: String(... ?? '')`、`path: String(... ?? '')`、`match_kind: kind === 'prefix' ? 'prefix' : 'exact'`。
- `wafFormToSettings()`：逐条 `{ host: host.trim(), path: path.trim(), match_kind }`；
  **不要**在这里静默小写 host（校验会明确报错；输入框在 onChange 时小写，见 §3）。

### 2.3 校验（`validateWafForm` 内，错误键 `exemptions.<i>.<field>`）

与后端同规则（前端只做提前提示，后端仍是权威）：

| 字段 | 规则 | 错误文案（建议） |
|---|---|---|
| 数量 | ≤ 50 | `误报豁免最多 50 条` |
| `host` | 空允许；否则 `/^[a-z0-9.-]+$/`、≤253、不以 `.` 开头/结尾、不含 `..` | `站点必须是小写域名（a-z、0-9、.、-）` |
| `path` | 非空、以 `/` 开头、≤512、只含 ASCII 可见字符、禁止空白与 `? # " ; { } \ %` | `路径必须以 / 开头，且不能包含空白、? # " ; { } \ %` |
| `prefix` + `/` | 拒绝 | `前缀匹配不能是根路径 /（那等于整站关闭 WAF）` |
| 重复 | 同 `(host,path,match_kind)` 第二次出现 | `与前面的豁免重复` |

错误键命名示例：`errors['exemptions.0.path']`。

### 2.4 helpers（与 `addWafCustomRule` 等同风格）

```ts
export function addWafExemption(form: WafForm): WafForm                    // 达到 50 条不变
export function updateWafExemption(form: WafForm, index: number, patch: Partial<WafExemptionForm>): WafForm
export function removeWafExemption(form: WafForm, index: number): WafForm
export function wafExemptionCount(form: WafForm | null | undefined): number
```

## 3. `web-next/src/pages/security/waf-settings.tsx`

新增一个 `Exemptions` 组件并在 `CustomRules` 卡片之后、`请求限制` 卡片之前渲染。

- 卡片头：`误报豁免 <span class="text-xs font-normal text-ink-3">{n} / 50</span>`，
  `CardAction` 放「添加」按钮（`PlusIcon`，达到上限或 `disabled` 时禁用）。
- 说明（`text-xs text-ink-3`，放在 CardContent 顶部）：
  「命中以下路径时，跳过方法白名单、UA、扩展名、敏感路径、查询串与 URI 签名检查；
  IP 黑白名单与限流仍然生效。路径按 `$uri` 匹配，不含查询串；只对你确认误报的路径使用。」
- 空态：「还没有误报豁免。」
- 每行（照抄 `CustomRules` 的 `FieldGroup` / `Field` 写法）：
  - 站点 `Input`：`id="waf-exempt-host-<i>"`，placeholder「留空 = 所有站点」，
    `onChange` 时 `event.target.value.toLowerCase()`；help「小写域名；留空表示所有站点」。
  - 路径 `Input`：`id="waf-exempt-path-<i>"`，placeholder `/api/webhook`，`className="mono"`。
  - 匹配方式：复用「自定义规则」里目标字段所用的同一种控件（原生 `select` 或项目里的
    `Select`，先读 CustomRules 的写法），选项「精确 `/` 」「前缀」。
  - 删除按钮：`aria-label={'删除豁免 ' + (i + 1)}`，`size="icon-sm"`、`variant="ghost"`、`Trash2Icon`。
  - 字段错误用 `FieldError`，`data-invalid` / `aria-invalid` 与 CustomRules 一致。
- **不改保存逻辑**：仍由现有 `onSave` / `validateWafForm` / `wafFormToSettings` 全量提交。
- **不新增** fetch / 接口 / 内联 `<style>` / `style=` / 外链。

## 4. 测试

### 4.1 `waf.test.tsx` 纯函数（≥ 6）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 旧设置无 `exempt_uris` | `wafFormFromSettings` 得到 `exemptions: []` |
| 2 | 往返 | settings → form → payload，`exempt_uris` 逐字段相等；host/path 首尾空白被 trim |
| 3 | 非法路径 | 不以 `/` 开头、含 `?`、含空格各自返回对应 `errors['exemptions.0.path']` |
| 4 | 非法站点 | 大写、带端口、`*`、`..` 各自报错 |
| 5 | 前缀根路径 | `prefix + '/'` 报错；`exact + '/'` 通过 |
| 6 | 重复与上限 | 完全相同两条报错；51 条报错 |
| 7 | helpers | add / update / remove 不改原对象；达到 50 后 add 不变 |

### 4.2 组件（≥ 3，放在现有「WAF 防护设置」describe）

| # | 用例 | 断言 |
|---|---|---|
| 8 | 空态与添加 | 渲染「还没有误报豁免」；点添加出现站点/路径/匹配三件套 |
| 9 | 输入与保存 | 填 `Example.COM` 显示为 `example.com`、路径 `/api/x`、选前缀；点保存后 PUT body 的 `exempt_uris` 正确 |
| 10 | 删除 | 点「删除豁免 1」后行消失，保存 body 为空数组 |

### 4.3 server（1 条，只加测试）

在 `routes_waf.rs` 的 `mod tests` 仿照现有 `PUT /api/waf/settings` 用例加一条：
提交带 `exempt_uris` 的设置 → 200；响应 `settings.exempt_uris` 原样返回；
响应 `preview.http` 含 `$waf_exempt`（证明 C3-01 的生成已接上）。
**不要**改 handler。

## 5. 验收命令

```bash
cd web-next && npx vitest run src/pages/security/waf.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
python scripts/devbox.py test -p zaobot-server --filter waf
```

（全量 `npm test` / `devbox.py check` / 冒烟留给 C3-03 门禁；本任务不跑。）

报告：改动文件与理由、`exempt_uris` 的类型与转换代码、新卡片 JSX 关键段、新增测试名与计数、
各命令输出尾部；任何与任务书不一致处先停下说明。

## 6. 硬性约束（违反即打回）

- 不新增接口、不新增写路径、不改 `WAF` 生成逻辑（C3-01 的范围）。
- 不改 `waf-tab.tsx` / 总览 / 日志页；若类型收紧导致别处编译错误，**只做最小类型修正**并在报告里逐条列出。
- `lib/**` 不 import `components/**`；不用内联 style；不引外链；不新增依赖。
- 现有测试语义不放宽、不删除。
- UI 文案全中文；数字/单位与既有页面风格一致。
