# ADR-039：SSH 活跃会话终止（剧本动作层）

- 状态：**已采纳**（Cycle 34，2026-12-07）
- 日期：2026-12-07
- 关联：ADR-004（剧本引擎）、ADR-019（面板访问控制与防火墙）、ADR-026（危险剧本再认证）、ADR-031（界面直接执行）

## 背景

SSH 页面目前只做两件事：只读展示当前登录会话，以及展示 fail2ban 的封禁来源。
安全响应缺了一环：管理员看到可疑的活跃会话（异常来源、陌生用户、疑似盗用的
终端），只能去命令行手工 `pkill` 或 `loginctl`，面板本身无法立即断开它。

直接为 SSH 页加一个写端点（例如 `POST /ssh/sessions/{tty}/terminate`）会绕开
剧本体系已有的三层保护：

1. **审计**：剧本的每次执行都有参数、步骤与结果记录；
2. **再认证**：危险动作要求输入当前密码（ADR-026）；
3. **参数边界**：剧本动作是封闭枚举，不接受任意命令字符串。

因此本 ADR 决定：终止会话只作为**剧本动作**新增，通过既有的
`POST /playbooks/{id}/run` 执行，不新增直连写路由。

## 决策

### 一、只接受白名单形态的 tty

动作 `ssh_session_terminate` 只有一个参数 `tty`，格式白名单：

- `pts/<1-5 位数字>`，例如 `pts/0`、`pts/12345`；
- `tty<1-3 位数字>`，例如 `tty1`、`tty123`。

其他输入（`/dev/pts/0`、`pts/0/..`、`tty;rm`、带空格、超长数字等）在动作层
直接拒绝。终端的名字最终会进入 `pkill -t <tty>` 的参数位；引擎本就不经过
shell，白名单是第二道边界。

### 二、执行前二次核对当前会话

动作在发送任何信号之前，用固定 argv `who -u --ips`（失败回退 `who -u`）
重新读取登录会话列表，按行切分后要求第二列等于 `tty`：

- `who` 不可用或解析失败 → 失败，不执行；
- 目标 tty 不在列表 → 失败，**绝不盲杀**。

会话列表是唯一权威来源；剧本参数可能是过期页面渲染出来的，不能直接信。

### 三、loginctl 优先，pkill -TERM 回退

1. `loginctl list-sessions --no-legend`（固定 argv、5 秒超时），按空白切分，
   找到字段等于 tty 的行，取第一列为纯数字 session id（1-10 位）；
2. 找到则执行 `loginctl terminate-session <id>`（10 秒超时）；
3. loginctl 不存在、无匹配、或命令失败 → 记录原因，回退
   `pkill -TERM -t <tty>`（10 秒超时）；
4. 两种方法都失败 → 返回带两种原因的具体错误。

全部固定 argv、不经 shell，也不提供任意 PID / 命令入口。

### 四、终止后确认，不自动 KILL

发出终止信号后轮询 `who` 最多 2 秒（4 × 500ms）：

- tty 从列表消失 → 成功，返回 `tty`、`user`、`method`（`loginctl` / `pkill`）、
  `session_id`（loginctl 时有）、`terminated=true`；
- 仍在列表 → 失败，提示「已发送终止信号，但 <tty> 仍在当前会话列表；
  未强制 KILL」。

`-KILL` 会跳过进程清理、可能留下锁文件或损坏状态，本动作不自动升级。

### 五、预演只读，写动作再认证

- dry-run 只做 `who` 与 `loginctl list-sessions` 两项只读查询，输出将执行的
  命令计划，**绝不发送** `loginctl terminate-session` / `pkill`；
- 动作在 `TABLE` 中标记为写；加入 `ACTION_REAUTH`（ADR-026），自定义剧本
  即使写 `reauth: false` 也不能降级；
- 内置剧本 `ssh_session_terminate`：`danger: true`、`reauth: true`、单步、
  `timeout_secs: 30`。

### 六、与封禁分离

终止会话**不**自动封禁来源 IP。踢出解决「当前连接」，封禁解决「后续连接」，
两者策略不同（且封禁可能误伤共享出口）；封禁仍走 fail2ban 剧本。

## 后果

- 管理员可以直接在面板断开可疑会话，不必登录命令行；所有执行经过剧本审计、
  二次核对与再认证。
- **可能误踢自己**：tty 白名单只保证格式，不保证不是操作者当前会话。UI 在
  后续任务中必须警示，并在参数说明里点名终端。
- 依赖 utmp / systemd-logind：精简系统或容器里 `who` / `loginctl` 可能缺失；
  此时动作明确失败，不会猜测。
- 与 ADR-019 / ADR-026 的边界一致：不新增写路由、不提供任意命令、危险动作
  再认证；SSH 页面仍只读展示，写操作统一经剧本入口。

## 实测（C34-03，2026-12-07）

- **单元测试**：C34-01 合入时 `zaobot-playbook` 687 passed；C34-03 门禁
  `devbox.py check`（fmt / clippy / 全量 test）3194 passed。用例覆盖白名单拒绝、
  不在 `who` 列表拒绝、loginctl 优先 / 无匹配 / 执行失败回退 pkill、
  终止后 tty 仍存在时不自动 `-KILL`、写动作再认证等分支。
- **冒烟第 18 段**（假 `who` / `loginctl` / `pkill`，`--sections 18` 单跑
  170 PASS / 0 FAIL / 4 NOTE；宿主没有真实终止调用）：
  - 缺 `tty`、非法 tty（`../../bin/sh`）、不在 `who` 列表的 `pts/9` 都被拒绝，
    且假二进制日志里没有任何 `terminate-session` / `pkill`；
  - 预演返回 `dry_run`，计划含 `loginctl terminate-session 2`；日志里只有只读的
    `loginctl list-sessions`，没有终止命令，会话仍在；
  - 真跑 `pts/0` → 假 `loginctl` 收到 `terminate-session 2`，接口成功，
    `GET /api/ssh/sessions` 不再有 `pts/0`；
  - 让 `loginctl` 整体失败后真跑 `pts/1` → 回退 `pkill -TERM -t pts/1`，
    接口成功，会话列表只剩 `pts/2`；
  - 运行记录与审计含 `ssh_session_terminate`（审计 detail 为
    `playbook_run ... dry=false | tty=pts/0`），运行参数只有 `tty`，不含当前密码；
  - 全部终止命令由 `FAKEBIN` 里的假二进制接收，宿主未执行真实
    `loginctl terminate-session` / `pkill`。
- **未覆盖环境**：没有在「无 systemd-logind / 无 utmp」的真实主机上跑过
  （单元测试覆盖了 `who` / `loginctl` 缺失与失败分支）；真机上以非 root 运行、
  user session 的权限差异未实测。1.10.19 发布门禁再跑全量 26 段冒烟；本任务
  未部署生产。
