# C11-02：防火墙页展示 Docker 暴露端口

> 状态：**待派发**。Cycle 11，2026-12-05。
> 依赖：C11-01 已交付并通过审查。
> 范围：`web-next/src/lib/security.ts`、`web-next/src/pages/security/firewall-tab.tsx`、
> `web-next/src/pages/security/security.test.tsx`。
> **不部署生产**。

## 1. 数据契约

`GET /api/firewall` 的 `item` 新增：

```json
"docker_ports": {
  "count": 2,
  "items": [
    {"container":"redis","ports":"0.0.0.0:6379->6379/tcp"},
    {"container":"web","ports":"0.0.0.0:80->80/tcp, [::]:80->80/tcp"}
  ]
}
```

空时 `count:0, items:[]`；顺序与后端一致。

## 2. `lib/security.ts`

```ts
export interface FirewallDockerPort {
  container?: string
  ports?: string
}
export interface FirewallDockerPorts {
  count?: number
  items?: FirewallDockerPort[]
}
```

`FirewallItem` 加 `docker_ports?: FirewallDockerPorts | null`。

新增纯函数：

```ts
/** 归一化容器端口清单：跳过空 container/ports；count 以实际列表长度为准（缺失时用 count）。 */
export function firewallDockerPorts(item: FirewallItem | null | undefined): FirewallDockerPort[]
```

- 只认对象数组；`container`/`ports` 用 `String()` trim 后非空才保留；
- 最多 20 条（防御异常响应）。

## 3. `firewall-tab.tsx`

`DOCKER_HINT` 的 Alert 目前是静态文案。改为：

- `const dockerPorts = firewallDockerPorts(item)`（在组件内可取 `item`）。
- `dockerPorts.length > 0` 时：
  - `AlertDescription` 第一行：
    `{n} 个容器把端口发布到所有网卡，绕过 ufw/firewalld：`
  - 列表：`<ul className="flex flex-col gap-1">`，每条
    `<li className="mono text-xs break-all"><span className="text-ink-3">{container}</span>：{ports}</li>`，
    最多 20 条；
  - 结尾一句：`面板不接管 DOCKER-USER；可把 publish 改为 127.0.0.1 由 nginx 反代，或用 Docker 自身规则限制。`
- 为空时保持原 `DOCKER_HINT` 文案不变。
- 关闭按钮与既有 AlertAction 不变；只读，无新写操作。

## 4. 测试（`security.test.tsx`）

纯函数（≥ 3）：
1. 正常 2 条：字段保留、顺序保持。
2. 缺字段/空字符串/非数组：跳过或返回空。
3. 超过 20 条截断。

组件（≥ 2）：
4. `docker_ports` 有 2 条时：Alert 显示数量、两个容器/端口、DOCKER-USER 提示。
5. 空/缺失：仍显示原 `DOCKER_HINT`，不出现“绕过”计数。

既有断言不放宽；夹具加字段即可。

## 5. 验收

```bash
cd web-next && npx vitest run src/pages/security/security.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

## 6. 硬约束

- 不新增接口/写路径；不改后端；`lib/**` 不 import components；无内联 style/外链/新依赖。
- 只读展示；390 不横向溢出；UI 全中文。
