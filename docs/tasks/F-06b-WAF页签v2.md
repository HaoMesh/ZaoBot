# F-06b WAF 页签 v2（总览 / 防护设置 / IP 名单 / 拦截日志）

> 依赖 F-06a（安全中心外壳）。功能对照 `crates/server/web/js/pages/security/waf.js`（998 行）与
> `store.js` 的 `WAF_TABS` / 文案常量、`web-tests/page-security-waf.test.js`（73 条）。
> 四个二级页签：总览 / 防护设置 / IP 黑白名单 / 拦截日志；地址 `?tab=waf&waf=<子页签>`（以 v1 为准，先读实现）。

## 范围

1. **总览**：
   - 状态组合（enabled / applied / include_present / coverage / unmanaged nginx），每种的文案与引导
     （未纳管 nginx → 去「环境」；未启用 → 去启用；include 缺失 → 说明）
   - 四张读数卡（拦截总数、今日、Top 规则、Top IP/受保护站点），**来源与口径照 v1**
   - 24 小时拦截趋势（shadcn 柱状/面积图）、攻击类型分布、Top IP 表
   - 「站点覆盖」抽屉：受保护 / 未受保护的站点与文件、缺失的 include 行
   - fail2ban 状态与此页签的联动（封禁/解封入口）
   - **能力边界文案固定可见**（不藏 tooltip）：只做 nginx 原生规则、不查 POST body、不做 JS 验证码；
     自动封禁由面板每 60 秒汇总 block.log、私网永不自动封
2. **防护设置**：全量表单（总开关、限流、方法白名单、敏感路径/扩展名、UA 黑名单、SQLi/XSS/LFI/RCE 正则、
   自定义规则），**全量 PUT**；读取失败/保存失败/校验失败的文案与位置；保存后的预览（http/server/ip-lists 三份配置）；
   启用/停用；**已知接口口径：`POST /waf/disable` 不持久化 `enabled=false`，UI 必须先 PUT 把 enabled 置 false 再 disable**
   ——这个规避要保留并在代码注释里写明。
3. **IP 黑白名单**：允许/拒绝两组、CIDR 校验、添加/删除、与 fail2ban 的封禁（手动 ban/unban）、
   私网自动封规则说明、名单为空的状态。
4. **拦截日志**：按规则/IP/状态筛选、时间与 UA 截断、一键封禁（走 ban 剧本）、刷新/自动刷新、
   空态；日志量大时的分页或上限照 v1。
5. **页签**：四个子页签单行可滚动（窄屏），深链接、非法值回落。

## 验收

```bash
cd web-next && npm run build && npm test        # >= F-04 基线 + 本任务 >= 30 条，两次连跑
cd .. && node scripts/web-test.mjs              # 1904
cd .. && python scripts/devbox.py build
python scripts/smoke-agent.py --keep            # 376 / 0
```

- 浏览器证据 `dist/verify/f-06b/`：四个子页签、状态组合（已启用/未启用/未纳管）、设置保存与校验失败、
  覆盖抽屉、日志筛选与一键封禁（冒烟沙箱）、1440 开合与 1024/768/375、明暗；量化同前；
  控制台 0 error / 0 CSP / 0 外部域名。
- **写操作只在冒烟沙箱的假 nginx / 假 fail2ban 上跑**：不许对 FRF 宿主真实 nginx 启用 WAF、
  不许 reload 真实 nginx。真实宿主只读展示。

## 可改文件

```
web-next/src/pages/security/**（waf 部分；外壳只在必要时加子页签扩展点）
web-next/src/lib/**（waf 查询、设置、动作封装）
web-next/src/components/**
web-next/src/**/*.test.*
dist/verify/f-06b/**
```

不碰 `crates/**`、`scripts/**`、旧前端。

## 回复里说明

- 功能清单对照（四个子页签逐条）
- 状态组合的判定表与文案
- 设置表单的字段/校验/全量 PUT；disable 的规避写法
- 覆盖抽屉与「未保护」判定
- 测试数、两次输出；四宽度量化；截图清单；冒烟/旧测试数字；未验证项、需裁决的事