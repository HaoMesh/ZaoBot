# C12-03：Compose 卡片视图的真实浏览器视觉验收

> 状态：**待派发**。Cycle 12，2026-12-05。
> 依赖：C12-02 门禁通过。
> 范围：**只准备预览、拦截接口、截图与量测；不改代码**。
> **不部署**。

## 1. 步骤

1. `python scripts/devbox.py preview start --port 20090`（会重建并重启；Bash 超时 600000ms）。
2. 浏览器登录 `http://192.168.5.105:20090`（admin + 脚本打印的口令）。
3. 用 Playwright `context.route` 拦截（打开页面前注册）：
   - `**/compose/projects` → 200：
     ```json
     {"items":[
       {"name":"shop","services":["web","db"],"container_count":2,"running_count":1,
        "working_dir":"/var/lib/zaobot/compose/shop","managed":true,"file_exists":true},
       {"name":"ext","services":["db"],"container_count":1,"running_count":1,
        "working_dir":"/srv/ext","managed":false,"file_exists":true},
       {"name":"multi","services":["api","worker","cache","queue","cron"],"container_count":5,
        "running_count":5,"working_dir":"/srv/multi","managed":false,
        "multiple_config_files":true,"file_exists":true},
       {"name":"gone","services":["web"],"container_count":1,"running_count":1,
        "working_dir":"/srv/gone","managed":false,"file_exists":false},
       {"name":"parked","services":[],"container_count":0,"running_count":0,
        "working_dir":"/var/lib/zaobot/compose/parked","managed":true,"file_exists":true}
     ]}
     ```
   - `**/containers/status` → 200 真实形状（如 `{"installed":true,"running":true,"containers":0}`，
     以现有类型为准；只为页面能挂载）。
4. 打开 `http://192.168.5.105:20090/containers?tab=compose`，等「Compose 项目」出现。
5. 1440×900：
   - 默认列表视图截图 `compose-list-1440.png`；
   - 点「卡片视图」，截图 `compose-cards-1440.png`；
   - 量测并贴 JSON：`aria-label="Compose 项目卡片"` 容器 rect、卡片数量、每张卡 rect、
     网格列数（按 top 分组）、页面 `scrollWidth/innerWidth`、卡片内是否溢出；
   - 确认 `shop` 卡片显示 2 个服务、`multi` 显示 4 个服务 + `+1`、`gone` 有「配置缺失」、
     `parked` 显示「无服务」；`查看容器` 与操作菜单都在。
6. 刷新页面：确认仍为卡片视图（localStorage 记忆）；再切回列表确认持久。
7. 390×844：切到卡片视图后截图 `compose-cards-390.png`；报告 `scrollWidth<=innerWidth`、
   单列宽度、卡片是否裁切、徽标/操作是否溢出。
8. 结束后 `python scripts/devbox.py preview stop`，确认无残留。

## 2. 硬约束

- 不改代码/文档；截图只写 `dist/verify/c12-03/`；不写宿主 Compose 文件/Docker。
- 不碰 FRF 其它项目；不部署；报告不出现明文口令。
- 若拦截未生效，停下报告，不伪造结论。

## 3. 报告

预览状态、拦截证据、截图绝对路径、1440/390 DOM 量测、列表/卡片切换与持久化结果、控制台异常
（忽略 COOP 与登录前 401）、任何错位/溢出。
