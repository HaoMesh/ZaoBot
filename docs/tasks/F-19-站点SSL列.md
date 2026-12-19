# F-19 站点列表 SSL 证书列真实状态

> 用户 IA 要求网站列表有「SSL证书」列；M16 证书库已完成，但列表仍是占位「—」+「证书管理尚未上线」。
> 本任务纯前端，把证书库的真实状态接到列表；不改后端、不建库。

## 现状
- `web-next/src/pages/sites/list.tsx` 的 `SslCell` 恒为 `—`，title 写「证书管理尚未上线」。
- `web-next/src/lib/certs.ts` 已有 `useCerts`、`Cert`（domains、days_left、usable、source 等）。
- `Site` 有 `listen: string[]`，HTTPS 站点包含 `443 ssl`；`domain` 是主域名。

## 要做的
1. `pages/sites/index.tsx` 调 `useCerts(true)`，把证书列表传入 `SitesListView`（或列表内部查询；只调一次，不在每行查）。
2. `SslCell` 规则（按顺序）：
   - 站点 `listen` 不含 443/ssl → `—`（title「纯 HTTP」）；
   - 有 HTTPS，证书库有证书的 `domains` 包含站点 `domain`（大小写不敏感；www 别名算匹配）：
     - `usable && days_left > 30` → `有效 · 剩余 N 天`（绿）；
     - `days_left <= 30 && >= 0` → `即将到期 · 剩余 N 天`（黄）；
     - `days_left < 0` → `已过期`（红）；
     - `!usable` → `不可用`（红，title 给原因）；
   - 有 HTTPS 但证书库无匹配 → `外部证书`（中性，title「证书库未登记，可能由宿主管里；详情页可查看」）。
3. 不新增接口调用风暴：证书查询在列表层一次；loading 时 SSL 列显示骨架/`—`，不 500。
4. 375 宽度列不溢出；title 文案提供完整信息。
5. `lib/sites.ts` 或 `lib/certs.ts` 加纯函数 `siteSslStatus(site, certs)`（或等价），返回 `{tone,label,title,days}`，测试覆盖：HTTP、无匹配、有效、即将到期、过期、不可用、大小写与 www。
6. 改 `sites.test.tsx` 的旧断言「所有行 — 且 title 证书管理尚未上线」为真实状态断言；不伪造数据。

## 验收（小改）
```bash
cd web-next && npx tsc --noEmit && npx vitest run src/pages/sites
```
- 不跑全量 build/check/冒烟；不碰后端、证书 API、其它页面。
- 回复：映射规则、测试数字、未验证项。

## 发布说明（下版）
- 网站列表 SSL 列显示真实证书状态（有效/即将到期/已过期/不可用/外部证书）；纯 HTTP 显示 —。
