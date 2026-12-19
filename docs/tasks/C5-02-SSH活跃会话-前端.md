# C5-02：SSH 活跃会话（前端卡片）

> 状态：**待派发**。Cycle 5，2026-12-05。
> 依赖：C5-01（`GET /api/ssh/sessions`）已交付并通过审查。
> 范围：`web-next/src/lib/ssh.ts`、`web-next/src/pages/security/ssh-tab.tsx`、
> `web-next/src/pages/security/ssh.test.tsx`。
> **不部署生产**。

## 0. 一句话

在 SSH 页签「基础设置」里、防爆破卡片之前，加一张只读的「当前登录会话」卡片：
列出 `who -u --ips` 的会话；来源 IP 若在 `zaobot-sshd` 封禁列表里，打「已封禁」徽标。
**没有写操作、没有踢人、没有新接口**。

## 1. 接口契约（C5-01 已定，不许改名）

```json
GET /api/ssh/sessions
{ "available": true, "note": null,
  "sessions": [{"user":"root","tty":"pts/0","login_at":"2026-12-04 23:12","idle":".","pid":1234,"host":"192.168.5.10"}] }
```

- `available=false` 时 `sessions=[]`、`note` 为原因。
- `host` 可能为 `null`（本地控制台）。

## 2. `web-next/src/lib/ssh.ts`

```ts
export interface SshSession {
  user?: string
  tty?: string
  login_at?: string
  idle?: string
  pid?: number | null
  host?: string | null
}

export interface SshSessionsResponse {
  available?: boolean
  note?: string | null
  sessions?: SshSession[]
}

export const SSH_SESSIONS_POLL_MS = 15000

/** 会话列表：15 秒可见轮询；keepPreviousData；切回页签立即补一次。 */
export function useSshSessions(active: boolean) { /* 照抄 useFail2banBanned 的写法 */ }

/** 来源是否在 zaobot-sshd 封禁列表里（host 为空或列表为空 → false；精确字符串匹配）。 */
export function sshSessionBanned(session: SshSession | null | undefined, bannedIps: string[]): boolean
```

查询 key 用 `['ssh', 'sessions']`，`queryFn: () => api.get<SshSessionsResponse>('/ssh/sessions')`，
`enabled: status === 'authed' && active`，`retry: false`，`staleTime: 0`，
`refetchInterval: active ? interval : false`。

## 3. `ssh-tab.tsx`

- 在 `basics` tabpanel 里、`<FactsTable … />` 之后、`<SshFail2ban … />` **之前**渲染
  `<SshSessions active={active} bannedIps={…} />`。
- `bannedIps` 来自已有的 `f2bBanned.data`：`((f2bBanned.data?.banned?.sshd) || [])`。
- 新组件 `SshSessions`（同文件内）：
  - `Card` + `CardHeader`：标题「当前登录会话」+ `<span class="text-xs font-normal text-ink-3">{n} 个</span>`；
    `CardAction` 放刷新按钮（`RefreshCwIcon`、`size="icon-sm"`、`aria-label="刷新登录会话"`，
    `onClick={() => void query.refetch()}`，`disabled={query.isFetching}`）。
  - 说明（`text-xs text-ink-3`）：
    「每 15 秒刷新。来源 IP 若在 `zaobot-sshd` 封禁列表中会标「已封禁」；封禁只阻止新连接，
    不会断开已登录的会话。数据来自系统 `who`/utmp；部分精简系统不维护 utmp 时会一直为空。」
  - 状态：
    - `loading`（`isPending && !data`）→ 2 行 `Skeleton` 或一句「正在读取登录会话…」；
    - `available === false` → `<p class="text-sm text-ink-3">{note || '这台机器上无法读取登录会话（who 不可用）'}</p>`；
    - `sessions` 为空 → 「没有检测到登录会话。」；
    - 否则列表：每行 `div`，`aria-label="SSH 登录会话"` 的 `ul`/`li`；
      `flex flex-wrap items-center gap-x-4 gap-y-1 rounded-md border p-2.5 text-sm`；
      字段用 `<span class="mono">` 显示 tty/host/pid；标签用 `text-ink-3` 小字。
  - 需封禁徽标：`sshSessionBanned(session, bannedIps)` → `<Badge variant="destructive">已封禁</Badge>`。
  - **不要**提供解封/踢人/封禁按钮；不要写 fetch；不要用内联 style。
- 所有字段按文本渲染（React 自动转义）；`host` 为空显示「本地」。

## 4. 测试（`ssh.test.tsx`）

- 夹具：在假 api 的 map 里加 `'GET /ssh/sessions': () => clone(SESSIONS)`（放在 `/ssh/status` 旁边）。
  `SESSIONS` 至少 3 条：一条带 IPv4 且在 `F2B.banned.sshd` 中、一条 `host:null`、一条 `available:false`
  变体由测试覆盖。
- 纯函数（≥ 2）：
  1. `sshSessionBanned`：host 命中/不命中/空 host/空列表。
  2. `useSshSessions` 的轮询间隔常量存在且为 15000（可选，若不易断言则省略）。
- 组件（≥ 4）：
  3. 渲染 3 条会话：用户/终端/来源/登录/空闲/PID 都在；`host:null` 显示「本地」。
  4. 封禁徽标：只在那条命中 `banned.sshd` 的行出现「已封禁」。
  5. `available:false`：显示 note，不渲染列表。
  6. 空列表：显示「没有检测到登录会话。」
  7. 点「刷新登录会话」会再次 `GET /ssh/sessions`（断言 `getCalls(fake.calls, '/ssh/sessions')` 计数 +1）。
- 不要改动既有测试语义；新增 `GET /ssh/sessions` 桩不能让既有用例的调用计数断言失效
  （若某条断言统计「所有 GET」总数，改为按路径统计或更新为实际值，并在报告里说明）。

## 5. 验收

```bash
cd web-next && npx vitest run src/pages/security/ssh.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

（全量 npm / check / 冒烟留给 C5-03。）

报告：新增类型/hook/helper 代码、卡片 JSX 关键段、测试名与 `ssh.test.tsx` 计数（改前→改后）、
三条命令尾部、任何偏离。

## 6. 硬性约束

- 不新增接口/写路径；不碰后端、playbook、docs；`lib/**` 不 import components。
- 不用内联 style / `<style>` / 外链；不新增依赖。
- 不显示无法获得的信息（不要把 host 反查成主机名）；`available=false` 时不伪造空列表为「正常」。
- UI 全中文；移动端不横向溢出。
