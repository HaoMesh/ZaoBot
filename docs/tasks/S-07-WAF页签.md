# S-07 安全中心：WAF 防火墙页签

> 上线冲刺（ADR-022 决策二）。依赖 S-01（外壳）、S-04a/S-04b（WAF 后端）、S-03（fail2ban）。
> 先读：`docs/tasks/S-04a-WAF引擎与配置生成.md`、`docs/tasks/S-04b-WAF应用接口与站点接入.md`
> 的「接口」与「设置模型」、`crates/server/web/js/pages/security/index.js`、设计系统 §6。

## 做到什么

WAF 页签四个二级页签：**总览 / 防护设置 / IP 黑白名单 / 拦截日志**。
能看拦截效果、改规则并应用、维护 IP 列表、从日志一键封禁。**能力边界要如实展示**
（不查 POST body、无 JS/验证码挑战）。

## 可改文件

```
crates/server/web/js/pages/security/waf.js        新建
crates/server/web/js/pages/security/index.js      只加页签注册与 import
crates/server/web/js/pages/security/store.js      按需
crates/server/web/assets/css/pages/security.css   WAF 段样式
crates/server/web-tests/page-security-waf*.test.js
crates/server/web-tests/fixtures/waf-*.json       状态、设置、统计、日志、coverage
```

不许碰：其他页面、组件库、`.rs`、`scripts/**`。

## 一、总览

数据：`GET /api/waf` + `GET /api/waf/stats`（挂载取一次；统计手动刷新）。

```
头卡    WAF 防火墙  [已启用/未启用/未应用]   [启用…/停用…] [应用配置…]
        说明：原生 nginx 规则（不检查 POST body，不提供 JS/验证码挑战）
四卡    今日拦截 / 累计拦截 / 最近 1 小时 / 受保护站点数
趋势    24 小时拦截柱状图（Chart）
分布    攻击类型（by_rule）条状；Top IP Top10 列表（每行带「封禁」按钮）
覆盖    [受保护站点] tag 列表；[未受保护] 列表 + 每行「复制 include 行」
```

- 顶部状态由 `enabled/applied/include_present/nginx_adopted` 组合：
  - 未纳管 nginx → 整页 Empty「WAF 需要先纳管 nginx」，按钮跳环境页
  - 已纳管但 include 不存在 → 提示「应用配置时会自动写入 include」
- 启用/停用/应用都是危险动作：确认框写明「会 reload nginx」；调用
  `POST /api/waf/apply` / `POST /api/waf/disable`（S-04b），成功刷新；失败展示 error
- 「封禁」来自 stats 的 top IP 或日志行 → `POST /api/waf/ban { ip }`；若 400 提示
  fail2ban 未安装，给安装命令文案
- 能力边界文案固定出现（不要藏进 tooltip）

## 二、防护设置

表单对应 `WafSettings`（S-04a）：

| 分组 | 控件 |
|---|---|
| CC 防护 | 启用开关；速率 rps(1..10000)、突发(0..10000)、并发连接(0..1000) |
| 方法 | 多选：GET/POST/HEAD/PUT/DELETE/OPTIONS/PATCH（默认前三个） |
| UA | 空 UA 拦截开关；黑名单 textarea（一行一条） |
| 路径与文件 | 敏感路径 textarea；危险扩展名 textarea |
| 签名规则 | 六个内置规则各一行开关（sqli/xss/lfi/rce/scanner/sensitive），显示名称与说明 |
| 自定义规则 | 行编辑：名称、目标（args/uri）、模式、启用；最多 50 条 |
| 限制 | 请求头/体超时秒、最大请求体字节 |

- 「保存」：`PUT /api/waf/settings` → 显示后端返回的 `preview`（三份配置文本，
  折叠在「预览」里，默认收起）；不应用
- 「保存并应用」：PUT 成功后确认（列出变更摘要：规则数、IP 数、限流是否开启）→
  `POST /api/waf/apply`；成功 toast「已应用并重载 nginx」；失败保留表单内容并展示错误
- 「恢复默认」：表单回默认值，需再保存才生效
- 前端只做明显校验（数字范围、每行长度），最终以后端拒绝为准，错误逐条展示

## 三、IP 黑白名单

- 两个 textarea（白名单 / 黑名单），一行一个 IP 或 CIDR；前端用简单规则提示明显错误
- 保存流程同防护设置（PUT → 可选应用）
- 顶部说明：白名单优先于黑名单；自动封禁由 fail2ban 负责（若已安装，显示 jail 状态，
  jail 未启用则给「去 SSH 安全页启用」链接）
- 列表只在这里编辑；日志里的「封禁」走 fail2ban，不直接改黑名单

## 四、拦截日志

数据：`GET /api/waf/logs?lines=&rule=&ip=`（尾读，最多 2000 行）。

- 筛选：规则下拉（固定 + 自定义名称）、IP 输入、行数（200/500/1000）
- 表格：时间 | IP | Host | 请求 | 规则 | UA（截断，title 显示全文）
- 每行「封禁」：确认后 `POST /api/waf/ban { ip }`
- 空态「最近没有拦截记录」；日志文件不存在时提示「WAF 启用后才会产生拦截日志」
- 手动刷新；页面可见时每 15 秒自动刷新（筛选条件保持不变）

## 五、测试（≥ 45）

夹具：`waf-status-off.json`、`waf-status-on.json`（含 coverage）、`waf-stats.json`、
`waf-settings.json`、`waf-logs.json`、`waf-apply-error.json`。

| 组 | 用例 |
|---|---|
| 总览 | 三种状态组合；四卡数值；趋势/分布/Top；边界文案固定出现；未纳管 Empty |
| 启用/停用 | 确认文案；apply/disable 调用；失败展示 |
| 设置 | 默认值；修改保存的 PUT body 逐字段；数字越界前端提示；自定义规则增删/上限；预览折叠；保存并应用的两步顺序；后端错误逐条 |
| IP 列表 | 两个 textarea 与 PUT body；明显非法 IP 提示；jail 状态链接 |
| 日志 | 筛选参数；表格渲染与 UA 截断；封禁调用；空态/文件不存在；15s 刷新与筛选保持 |
| 封禁失败 | fail2ban 未安装的 400 文案 |
| 键盘/焦点 | 二级页签可键盘切换；对话框焦点闭环 |

## 验收

```bash
node scripts/web-test.mjs
```

全绿；新增测试 ≥45；控制台零错误。

## 回复里说明

- `enabled/applied/include_present` 三种状态组合在 UI 上的区分
- 设置表单「只提交变化项」还是全量提交，为什么
- 预览文本的展示方式（不应用、不覆盖用户改动）
- 与 S-04b 实际响应的差异与兼容
- 一键封禁为什么走 fail2ban 而不是直接改黑名单
