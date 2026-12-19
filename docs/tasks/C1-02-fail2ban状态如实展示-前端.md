# C1-02：fail2ban 状态如实展示（前端）

> 状态：待派发。Cycle 1，2026-12-04。快照：`dist/snapshots/zaobot-20261204-200604-cycle1-pre.tar.gz`。
> 依赖：C1-01 已在 `GET /api/fail2ban` 的每个 jail 上新增
> `journalmatch` / `ignoreip` / `effective_journalmatch` / `effective_logpath` /
> `total_failed` / `currently_banned` / `healthy` / `health_detail`。
> **字段名以后端 `crates/playbook/src/f2b.rs` 的 `struct JailStatus` 为准**（已落地，不会再改名）。
> 后端正在打一个只改「取值解析与健康判定」的补丁（R2，见 C1-01 §2.6），**不涉及字段名**，
> 因此本任务可以与它并行；但 `effective_logpath` / `effective_journalmatch` 的值会是**剥掉装饰头之后的干净值**
> （后端已修），前端不要假设它带 `Current monitored log file(s):` 之类前缀。
> **不部署生产**。

## 0. 一句话

后端修好了「jail 读不到日志」；前端要做的只有一件事：**别再让用户以为防爆破在生效**。
jail 不健康时在卡片上直接说清楚，并给出可执行的下一步（重新应用）。

## 1. 背景（缺陷已实证）

Debian 13 + OpenSSH 10 上，ZaoBot 生成的 `zaobot-sshd` jail 选不中任何认证失败日志
（`journalmatch` 缺 `sshd-session`，`_SYSTEMD_UNIT=sshd.service` 在 Debian 上是 alias、journal 里 0 条）。
界面此前只有「jail 已启用」这一个绿徽标，用户无法知道它其实一条都没封。

上游对照：1Panel [#14466](https://github.com/1Panel-dev/1Panel/issues/14466)（open，同类缺陷：
界面显示已启用、实际只匹配 3.8% 的失败）。详细证据见 `docs/tasks/C1-01-fail2ban-Debian13静默失效修复-后端.md` §1 与 §8。

另有一处**文案与实现不符**（后端 C1-01 会补上 `ignoreip`，前端文案因此变为真实）：

- `web-next/src/lib/waf.ts:52` `WAF_PRIVATE_NOTE`：「fail2ban 的 ignoreip 覆盖私网网段：私网 IP 永不自动封禁」
- `web-next/src/lib/waf.ts:42` `WAF_AUTO_BAN_TEXT`：「自动封禁由面板每 60 秒汇总 block.log」——
  **这句是错的**：面板没有 60 秒汇总封禁逻辑，是 fail2ban 自己的 `zaobot-waf` jail 在读 `block.log` 自动封禁。
  本任务负责改掉这句文案（只改文案，不动 `alerting.rs`）。

## 2. 确定性梯度

**只读展示**。本任务不新增任何写操作、不新增接口调用、不新增剧本参数。
唯一的「动作」是引导用户点已有的「调整参数…」/「启用…」按钮（它们走既有 `fail2ban_enable` 剧本）。

## 3. 要做的改动

### 3.1 `web-next/src/lib/ssh.ts`：类型与纯函数

`F2bJail`（`ssh.ts:276-282`）**新增可选字段**（全部可选，缺失时前端不得报错）：

```ts
export interface F2bJail {
  enabled?: boolean
  maxretry?: unknown
  findtime?: unknown
  bantime?: unknown
  port?: unknown
  // —— 既有 TS 类型里缺、但后端一直在返回的两个字段 ——
  filter?: unknown
  backend?: unknown
  logpath?: unknown
  // —— C1-01 新增 ——
  journalmatch?: string | null
  ignoreip?: string | null
  effective_journalmatch?: string | null
  effective_logpath?: string | null
  total_failed?: number | null
  currently_banned?: number | null
  healthy?: boolean | null
  health_detail?: string | null
}
```

`filter` / `backend` / `logpath` 三个字段后端**早已返回**（`f2b.rs` 的 `JailStatus`），TS 类型里漏了。
本任务要补上，因为 `f2bSourceText` 需要 `backend`。**只补类型，不改后端，也不改它们的取值。**

新增纯函数（**必须导出并可单测，不依赖 React**）：

| 函数 | 行为 |
|---|---|
| `f2bJailHealth(jail): 'ok' \| 'unhealthy' \| 'unknown' \| 'off'` | `jail == null` 或 `enabled !== true` → `'off'`；`healthy === true` → `'ok'`；`healthy === false` → `'unhealthy'`；`healthy` 为 `null`/`undefined` → `'unknown'` |
| `f2bHealthText(jail): string` | `'unhealthy'` → `health_detail`（后端给的中文原因，原样）；`'unknown'` → `health_detail` 非空则用它，否则「无法确认防爆破是否生效：读取 fail2ban 运行时状态失败」；其余 → `''` |
| `f2bSourceText(jail): string` | 一行说明 jail 实际在读什么：`backend` 为 `systemd`（大小写不敏感）→ 「读取 systemd journal」；否则若 `effective_logpath` 非空 → 「读取文件 `<path>`」；若 `effective_journalmatch` 非空 → 「读取 systemd journal」；都拿不到 → 「日志来源未知」。**不要**把 `effective_journalmatch` 整串塞进这一行（很长），放 `title` 属性里 |
| `f2bCountText(value): string` | 数字 → 千分位（`12345` → `12,345`）；`null`/`undefined`/非有限数 → 「—」 |

**不得**改 `fail2banInstalled` / `fail2banRunning` / `fail2banJail` / `jailEnabled` / `banList` /
`f2bNumber` / `f2bParamText` / `f2bFormValues` / `validateF2bForm` / `f2bConfirmBody` /
`f2bDisableBody` / `f2bBanConfirmBody` / `f2bBanIpError` 的签名与语义——现有 48 条 SSH 测试依赖它们。

### 3.2 `web-next/src/pages/security/ssh-fail2ban.tsx`：卡片展示

在 `JailPanel`（`ssh-fail2ban.tsx:125-253`）里：

1. **徽标区**（`CardAction`，`:171-178`）：在现有 `StatusLamp`（运行中/未运行）与 `Badge`（jail 已启用/未启用）之外，
   **再添一个健康徽标**：

   | `f2bJailHealth` | 徽标 | 文案 |
   |---|---|---|
   | `ok` | `variant="ok"` | 「生效中」 |
   | `unhealthy` | `variant="danger"` | 「未生效」 |
   | `unknown` | `variant="muted"` | 「状态未知」 |
   | `off` | 不渲染 | — |

   现有两个徽标**保留不动**（不要合并、不要再造一个「已启用且生效」的复合徽标——状态越多越难读）。

2. **`enabled && jail` 分支**（`:188-199`）顶部插一条 `Alert`：

   - `unhealthy` → `<Alert variant="destructive">`，标题「防爆破未生效」，
     描述用 `f2bHealthText(jail)`；`AlertAction` 里放一个按钮「重新应用」，
     点击调用**已有的** `onAdjust()`（打开调整参数对话框，走既有 `fail2ban_enable` 剧本）。
     **不要**新写一个 mutation。
   - `unknown` → `<Alert variant="warning">`，标题「无法确认防爆破是否生效」，描述用 `f2bHealthText(jail)`。无按钮。
   - `ok` / `off` → 不渲染 Alert。

3. **`ParamsGrid`（`:76-87`）下面加一行「日志来源」**：`f2bSourceText(jail)`，
   `title` 属性放 `effective_journalmatch` 全文（拿不到就不设 `title`）。
   同一行右侧显示「累计失败 N 次」（`f2bCountText(total_failed)`）。窄屏（`<640px`）这一行要能换行，不横向溢出。

4. **不新增**任何 `useQuery` / `useMutation` / `fetch`；`SshFail2ban`（`:255-`）的 props、
   轮询（`F2B_POLL_MS = 15000`）、`runs.dryThenRun` 调用全部不变。

### 3.3 `web-next/src/lib/waf.ts`：只改两句文案

| 常量 | 现状 | 改成 |
|---|---|---|
| `WAF_AUTO_BAN_TEXT`（`:42`） | 「自动封禁由面板每 60 秒汇总 block.log；私网 IP 永不自动封禁。」 | 「自动封禁由 fail2ban 的 zaobot-waf jail 读取 block.log 完成，面板不自行封禁；私网 IP 永不自动封禁。」 |
| `WAF_PRIVATE_NOTE`（`:52`） | 「fail2ban 的 ignoreip 覆盖私网网段：私网 IP 永不自动封禁，避免误伤内网与面板自己。」 | 保持原文不动（后端补上 `ignoreip` 后这句即为真）。**如果 C1-01 未能落地 `ignoreip`，改为**「面板生成的 jail 未设置 ignoreip：内网 IP 也会被封禁」——按 C1-01 的实际结果二选一，并在报告里写明选了哪个 |

**只改这两处字符串**。`lib/waf.ts` 其余内容一个字都不动。

## 4. 可改文件（越界即打回）

```
web-next/src/lib/ssh.ts                        # 类型 + 4 个纯函数
web-next/src/pages/security/ssh-fail2ban.tsx   # 徽标 + Alert + 日志来源行
web-next/src/lib/waf.ts                        # 仅 WAF_AUTO_BAN_TEXT（+ 必要时 WAF_PRIVATE_NOTE）
web-next/src/pages/security/ssh.test.tsx       # 新增用例
web-next/src/pages/security/waf.test.tsx       # 仅当文案断言需要同步时
```

**不得修改**：`web-next/src/lib/security.ts`、`web-next/src/lib/runs.ts`、`web-next/src/lib/services.ts`、
`web-next/src/components/**`、`web-next/src/pages/security/**` 里除上面两个文件外的任何文件、
`web-next/src/App.tsx`、`web-next/src/styles/**`、`crates/**`、`scripts/**`、`docs/**`、
`package.json`、`package-lock.json`、`vite.config.ts`、`vitest.config.ts`、`tsconfig.json`。

**分层守卫**：`lib/**` 不得 `import` `components/**`（`src/test/guards.test.ts` 会拦）。
本任务在 `lib/ssh.ts` 与 `lib/waf.ts` 里只加纯类型与纯函数，不引入任何 import。

## 5. 测试要求

写在 `web-next/src/pages/security/ssh.test.tsx`（沿用现有 `describe('防爆破')` 的夹具与 mock 方式，`:823-`）。至少：

| # | 用例 | 断言 |
|---|---|---|
| 1 | `f2bJailHealth` 四态 | `null` / `enabled:false` → `'off'`；`healthy:true` → `'ok'`；`healthy:false` → `'unhealthy'`；`healthy` 缺失 → `'unknown'` |
| 2 | `f2bHealthText` | `unhealthy` 原样返回 `health_detail`；`unknown` 返回那句固定中文；`ok`/`off` 返回 `''` |
| 3 | `f2bSourceText` / `f2bCountText` | `backend:'systemd'` → journal；`effective_logpath:'/x'` → 文件路径；都无 → 未知；数字千分位、`null` → 「—」 |
| 4 | 卡片：健康 jail | 徽标区同时出现「运行中」「jail 已启用」「生效中」；**没有** Alert |
| 5 | 卡片：不健康 jail | 出现「未生效」徽标与 `Alert`（`variant="destructive"`），标题「防爆破未生效」，描述是后端 `health_detail` 原文；点「重新应用」打开的是**调整参数**对话框（不是新请求） |
| 6 | 卡片：状态未知 | 出现「状态未知」徽标与 warning Alert，无按钮 |
| 7 | 卡片：日志来源行 | 显示「读取 systemd journal」，`title` 等于 `effective_journalmatch` 全文；`total_failed: 12345` → 「12,345」 |
| 8 | 旧响应兼容 | jail 对象**只有**旧字段（`enabled/maxretry/findtime/bantime/port`）时不报错、不渲染健康徽标以外的任何新元素，也不渲染 Alert（`healthy` 缺失 → `'unknown'` → **要**渲染 warning Alert？见下方裁定） |
| 9 | WAF 文案 | `WAF_AUTO_BAN_TEXT` 不再含「每 60 秒汇总」；含「fail2ban」与「zaobot-waf」 |
| 10 | 不回归 | 现有 48 条 SSH 测试与 79 条 WAF 测试全绿，一条都不改语义 |

**用例 8 的裁定**：`healthy` 缺失 = 后端是旧版本或读取失败。**必须渲染 warning Alert**（「无法确认防爆破是否生效」），
而不是当作健康。这与 `f2bJailHealth` 返回 `'unknown'` 一致，也是本任务的目的——不许静默乐观。

## 6. 验收标准

1. `cd web-next && npx vitest run src/pages/security/ssh.test.tsx src/pages/security/waf.test.tsx` 全绿。
2. `cd web-next && npx tsc --noEmit` 0 error。
3. **因为动了 `web-next/src/lib/**`，必须跑全量** `cd web-next && npm test`（含 `src/test/guards.test.ts` 分层守卫），
   全绿且不得少于改动前的测试总数（基线 86 files / 1970 tests）。
4. `cd web-next && npm run build` 通过。
5. **不跑** Rust 测试、不跑 `devbox.py`、不跑冒烟（前端改动不涉及后端）。
6. 报告里列出：改了哪些文件、新增用例名与断言要点、`npm test` 的 files/tests 前后数字、`tsc` 与 `build` 的真实输出尾部。

## 7. 版式约束（沿用既有教训）

- **禁止用 JavaScript 量文字算布局**。日志来源行用 CSS 换行（`flex-wrap` + `min-w-0` + `truncate`），不量宽度。
- **宽屏不许为窄屏退步**：1440 下徽标区三个徽标排成一行，不换行；390 下允许换行但**不横向溢出**。
- 不新增 `<style>`、不注入内联 style（Strict CSP）；只用 Tailwind class 与既有 `Badge` / `Alert` / `Button` 组件。
- 迭代上限：一次完整验证 + 一次数值微调。达不到就在报告里如实写明并给保守退路。

## 8. 硬性约束（违反即打回）

- 不新增写操作、不新增接口、不新增剧本参数；`runs.*` 的调用点一个都不新增。
- `lib/**` 不得 import `components/**`。
- 不引入任何新依赖、不引外部 CDN / 字体 / 图片（运行期零外部请求）。
- 不在 Windows 本机跑 cargo；本任务**只跑 npm**（前端测试本来就在本机跑，见 `docs/路线图-v1.0.md` §5）。
- 不部署生产。
