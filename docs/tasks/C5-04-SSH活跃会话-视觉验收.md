# C5-04：SSH 活跃会话卡片的真实浏览器视觉验收

> 状态：**待派发**。Cycle 5，2026-12-05。
> 依赖：C5-03 门禁通过（需要当前 release 二进制）。
> 范围：**只准备预览、拦截接口、截图与量测；不改代码**。
> **不部署生产**。

## 0. 为什么

新增的「当前登录会话」卡片有全新的行布局（6 个字段 + 封禁徽标），jsdom 测试只验证内容，
不验证 1440/390 的真实排版。用 Playwright 拦截 `/api/ssh/sessions` 与 `/api/fail2ban`
造出确定数据（FRF 没有 utmp，真实接口会为空），避免写宿主。

## 1. 步骤

1. `python scripts/devbox.py preview start --port 20090`（会构建并重启；Bash 超时 600000ms）。
2. 浏览器登录 `http://192.168.5.105:20090`（admin + 脚本打印的口令）。
3. Playwright 路由拦截（`page.route`），在打开页面**之前**注册：
   - `**/api/ssh/sessions` → 200：
     ```json
     {"available":true,"note":null,"sessions":[
       {"user":"root","tty":"pts/0","login_at":"2026-12-05 00:10","idle":".","pid":4321,"host":"192.168.5.10"},
       {"user":"admin","tty":"pts/1","login_at":"2026-12-04 23:40","idle":"old","pid":4322,"host":"host.example"},
       {"user":"deploy","tty":"pts/2","login_at":"2026-12-04 23:30","idle":"00:05","pid":4323,"host":null}
     ]}
     ```
   - `**/api/fail2ban` → 200：在真实响应形状上把 `banned.sshd` 设为 `["192.168.5.10"]`
     （`jails` 用 `{sshd:null,waf:null}` 即可，页面其它区域能降级）。
4. 打开 `http://192.168.5.105:20090/security?tab=ssh`，等「当前登录会话」卡片出现。
5. 1440×900 截图 `E:\ROOT\ZaoBot\dist\verify\c5-04\ssh-1440.png`；
   量测并贴出：
   - 卡片 rect、标题文本与计数；
   - 3 条 `li[aria-label="SSH 登录会话"]`（或列表内 li）的 rect；
   - 「已封禁」徽标出现次数与所在行的用户；
   - 页面 `scrollWidth/innerWidth`；
   - 卡片位于 FactsTable 与防爆破卡之间（按 y 坐标）。
6. 390×844：重新加载后同样拦截，截图 `ssh-390.png`；报告
   `scrollWidth <= innerWidth`、每条 li 的宽度、字段是否换行、徽标是否溢出。
7. 结束后 `python scripts/devbox.py preview stop`，确认进程无残留。

## 2. 硬约束

- 不改任何代码/文档；截图只写 `dist/verify/c5-04/`。
- 不写宿主 utmp/authorized_keys/fail2ban；预览只用 `/tmp/zaobot-preview`。
- 不碰 FRF 其它项目；不部署。
- 报告里不出现明文口令。

## 3. 报告

预览状态、拦截是否生效（控制台/网络）、两张截图路径、1440 与 390 的 DOM 量测 JSON、
任何错位/溢出/徽标错行、控制台异常（忽略 COOP 与登录前 401）。
