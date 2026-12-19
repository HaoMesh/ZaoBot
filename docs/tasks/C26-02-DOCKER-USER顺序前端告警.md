# C26-02：DOCKER-USER 顺序前端告警

> 状态：**已完成**。Cycle 26，2026-12-06。
> 依赖：C26-01 接口契约（并行开发，按契约 mock）。
> 范围：`web-next/src/lib/security.ts`、`pages/security/firewall-tab.tsx` 与测试。只读。

## 1. 类型

`FirewallDockerUser` 增加：
```ts
order_ok?: boolean | null
order_note?: string | null
forward_jumps?: string[]
```
- 归一化：`order_ok` 只认布尔；`forward_jumps` 只认字符串数组（≤12，空串过滤）；`order_note` 字符串。
- 新增 `firewallDockerOrderText(item): string | null`：可用时返回 order_note；不可用返回 null。
- 新增 `firewallDockerOrderBad(item): boolean`：仅 `order_ok === false`。

## 2. UI（firewall-tab.tsx）

- 在 Docker 提示 Alert 内，`dockerUserText` 下方显示 `orderText`（`text-xs text-ink-3`）。
- 当 `dockerDockerOrderBad`：在 Docker 提示 Alert **之前**渲染一条 destructive Alert：
  - 标题：「DOCKER-USER 顺序异常，规则可能不生效」
  - 描述：`order_note` +「面板不接管 DOCKER-USER；请人工检查 FORWARD 顺序，或把容器 publish 改为 127.0.0.1 由 nginx 反代。」
  - 不提供任何「修复/接管」按钮；不自动改规则。
- `order_ok === null`：仅文字说明，不弹错误。
- `docker_user` 为 null / 无 docker ports：行为不变。
- 390 下 Alert 与列表不横向溢出；现有 DOCKER_HINT、暴露端口清单、关闭按钮保留。

## 3. 测试

- order_ok=true → 正常顺序文案，无 destructive Alert。
- order_ok=false → 标题、order_note、绑回环建议可见；无写按钮。
- order_ok=null → note 可见，不显示异常标题。
- docker_user=null / 无端口 → 现有提示不变。
- 390 class 断言无 `min-w-[` / 不引入固定宽。
- 保持现有防火墙测试通过。

## 4. 验收

```bash
cd web-next && npx vitest run src/pages/security
cd web-next && npm run build
```

报告：字段/函数、UI 位置、测试计数、build 结果、偏离。
