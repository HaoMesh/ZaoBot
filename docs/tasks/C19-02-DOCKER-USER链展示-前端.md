# C19-02：防火墙页显示 DOCKER-USER 链状态

> 状态：**待派发**。Cycle 19，2026-12-05。
> 依赖：C19-01 已交付并通过审查。
> 范围：`web-next/src/lib/security.ts`、`web-next/src/pages/security/firewall-tab.tsx`、
> `web-next/src/pages/security/security.test.tsx`。
> **不部署生产**。

## 1. 数据

`GET /api/firewall` 的 `item.docker_user`：

```json
{"available":true,"backend":"iptables","chain_exists":true,"rules":2,"note":null}
```

无 Docker 暴露端口时为 `null`。

## 2. `lib/security.ts`

```ts
export interface FirewallDockerUser {
  available?: boolean
  backend?: string | null
  chain_exists?: boolean
  rules?: number
  note?: string | null
}
```

`FirewallItem` 加 `docker_user?: FirewallDockerUser | null`。

新增纯函数：

```ts
/** DOCKER-USER 状态文案；无 docker_user 时 null。 */
export function firewallDockerUserText(item: FirewallItem | null | undefined): string | null
```

- `!item?.docker_user` → `null`
- `available === false` → `无法读取 DOCKER-USER 链：{note || 'iptables/nft 不可用'}`
- `chain_exists === false` → `DOCKER-USER 链不存在（Docker 的 nftables 模式可能没有该链）`
- 存在：`DOCKER-USER 链：{rules} 条规则（{backend || '未知后端'}）`；
  当 `rules === 0` 追加 `，Docker 发布端口未在链上做额外限制`。

## 3. `firewall-tab.tsx`

在 C11 的 Docker Alert 卡片内、容器/端口清单之后、DOCKER-USER 提示句之前，追加一行
`<span className="text-xs text-ink-3">` 显示 `firewallDockerUserText(item)`（null 不渲染）。
提示句保留；不新增按钮/写操作。

## 4. 测试（`security.test.tsx`）

纯函数（≥ 4）：
1. null → null；`available:false` → 含「无法读取」与 note。
2. `chain_exists:false` → 含「不存在」「nftables」。
3. 存在 2 条 iptables → 含「2 条规则」「iptables」。
4. 0 条 → 含「未在链上做额外限制」。

组件（≥ 2）：
5. docker_ports 非空 + docker_user iptables/2 → Alert 显示链状态，且仍显示容器清单。
6. 无 docker_user → 不出现「DOCKER-USER 链：」状态行（原提示句仍在）。

既有断言不放宽；夹具补字段。

## 5. 验收

```bash
cd web-next && npx vitest run src/pages/security/security.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

## 6. 硬约束

- 不新增接口/写路径；不改后端；`lib/**` 不 import components；无内联 style/外链/新依赖。
- UI 全中文；390 不横向溢出。
