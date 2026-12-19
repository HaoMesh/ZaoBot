# C6-02：nftables 只读识别（前端空态）

> 状态：**待派发**。Cycle 6，2026-12-05。
> 依赖：C6-01 已交付并通过审查。
> 范围：`web-next/src/lib/security.ts`、`web-next/src/pages/security/firewall-tab.tsx`、
> `web-next/src/pages/security/security.test.tsx`。
> **不部署生产**。

## 1. 数据契约

`GET /api/firewall` 的 `item` 新增：

```json
"nftables": {"available": true, "tables": 2, "chains": 5, "rules": 17, "note": null}
```

有 ufw/firewalld 时该字段为 `null`。

## 2. 改动

### 2.1 `lib/security.ts`

```ts
export interface FirewallNftables {
  available?: boolean
  tables?: number
  chains?: number
  rules?: number
  note?: string | null
}
```

`FirewallItem`（现有类型）增加 `nftables?: FirewallNftables | null`。
新增纯函数（可测）：

```ts
/** 空态文案：nft 可用时说明数量；不可用/未探测时返回 null。 */
export function firewallNftablesText(item: FirewallItem | null | undefined): string | null
```

- `available !== true` → `null`
- `tables+chains+rules === 0` → `nft 可用，但当前没有规则（面板不管理 nftables）。`
- 否则 → `检测到 nftables：{tables} 张表 / {chains} 条链 / {rules} 条规则；面板不管理 nftables。`
- 数字缺失按 0；用千分位不必要（规则数一般不大）。

### 2.2 `firewall-tab.tsx`

`FirewallEmpty` 增加可选 `nftablesText?: string | null`（或直接传 `item`）：
- 有文案时，`EmptyState` 的 `body` 改为：
  「{nftablesText} 装上 ufw 或 firewalld 并启用后，这里会显示状态与规则。」
  标题仍是 `FIREWALL_EMPTY_TEXT`。
- 无文案时保持现状。
- 调用处 `FirewallEmpty onRefresh={refresh} rechecking={rechecking} nftablesText={firewallNftablesText(item)}`。
- 不改规则表 / 启停 / 追加 / 删除逻辑。

## 3. 测试（`security.test.tsx`）

纯函数（≥ 3）：
1. `nftables=null` / `available:false` → `null`
2. 空规则集 → 「nft 可用，但当前没有规则」
3. 2/3/5 → 文案含「2 张表」「3 条链」「5 条规则」

组件（≥ 2）：
4. 空态 + nftables 可用：`FirewallEmpty` 的 body 含「检测到 nftables」与「装上 ufw 或 firewalld」。
5. 空态 + nftables null：body 仍是原来的「装上 ufw 或 firewalld…」，不出现「nftables」。

既有断言不放宽；若 `FirewallItem` 夹具需要加 `nftables: null`，属类型补齐，报告里说明。

## 4. 验收

```bash
cd web-next && npx vitest run src/pages/security/security.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

（全量 / check / 冒烟留给 C6-03。）

## 5. 硬性约束

- 不新增接口/写路径；不改后端；`lib/**` 不 import components；无内联 style/外链/新依赖。
- 不改防火墙规则表的任何行为；只改空态展示。
- UI 全中文；390 不横向溢出。
