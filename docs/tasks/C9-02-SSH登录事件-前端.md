# C9-02：SSH 最近登录事件（前端卡片）

> 状态：**待派发**。Cycle 9，2026-12-05。
> 依赖：C9-01（`GET /api/ssh/logins`）已交付并通过审查。
> 范围：`web-next/src/lib/ssh.ts`、`web-next/src/pages/security/ssh-tab.tsx`、
> `web-next/src/pages/security/ssh.test.tsx`。
> **不部署生产**。

## 1. 数据契约

```json
GET /api/ssh/logins
{ "available": true, "note": null,
  "events": [{"at":"2026-12-05T02:07:45+0800","kind":"success","user":"root",
              "ip":"192.168.5.10","port":52344,"method":"publickey"}] }
```

`kind` 为 `success` / `failed`；`port`/`method` 可空；最多 20 条，最新在前。

## 2. `lib/ssh.ts`

```ts
export interface SshLoginEvent {
  at?: string
  kind?: string
  user?: string
  ip?: string
  port?: number | null
  method?: string | null
}
export interface SshLoginsResponse {
  available?: boolean
  note?: string | null
  events?: SshLoginEvent[]
}
export const SSH_LOGINS_POLL_MS = 30000

/** 最近登录事件：30 秒可见轮询；keepPreviousData；切回页签立即补一次。 */
export function useSshLogins(active: boolean) { /* 照抄 useSshSessions */ }

/** 事件归类：只认 success/failed，其它按 unknown。 */
export function sshLoginKind(event: SshLoginEvent | null | undefined): 'success' | 'failed' | 'unknown'
```

查询 key `['ssh','logins']`，`enabled: status === 'authed' && active`。

## 3. `ssh-tab.tsx`

在 basics tabpanel 里、`<SshSessions … />` 之后、`<SshFail2ban … />` 之前新增 `SshLoginsCard`：

- 标题「最近 SSH 登录」+ `最近 20 条`；`CardAction` 刷新按钮 `aria-label="刷新登录事件"`。
- 说明：「来自 systemd journal（ssh/sshd）；最多 20 条，最新在前。失败事件取决于 sshd 日志级别。」
- 状态：加载骨架 → 请求失败文案 → `available=false` 显示 note → 空态「没有读取到 SSH 登录事件。」
  → 列表。
- 每条：时间（原样或去掉 `T`/时区，保留可读）、结果徽标（成功 `ok` / 失败 `destructive` / 未知 `neutral`）、
  用户、来源 `ip:port`（IPv6 用方括号）、方法。
- 只读，无按钮（刷新除外）、无新接口、无内联 style。

## 4. 测试（`ssh.test.tsx`）

- 假 api map 加 `'GET /ssh/logins': () => clone(LOGINS)`；夹具 3 条（success/failed/无 method）。
- 纯函数（≥1）：kind 归类。
- 组件（≥4）：
  1. 渲染 3 条：成功/失败徽标、用户、来源、方法可见。
  2. `available=false` 显示 note，不渲染列表。
  3. 空事件显示空态。
  4. 刷新按钮再次 `GET /ssh/logins`（按路径计数 +1）。
- 既有断言不放宽；若某条「GET 总计数」受影响，按路径统计或更新实际值并说明。

## 5. 验收

```bash
cd web-next && npx vitest run src/pages/security/ssh.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

（全量 / check / 冒烟留给 C9-03。）

## 6. 硬约束

- 不新增接口/写路径；不改后端；`lib/**` 不 import components；无内联 style/外链/新依赖。
- UI 全中文；390 不横向溢出；`available=false` 不伪装成空列表。
