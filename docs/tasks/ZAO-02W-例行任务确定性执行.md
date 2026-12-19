# ZAO-02W：Bot 例行任务确定性执行（任务书）

- 状态：**等待 ZAO-01 完成后派发**
- 角色：后端/全栈子智能体；规划者只验收
- 思考强度：high
- 关联：ADR-061、ADR-042、ADR-060
- 目标：让 Bot 例行任务按固定 systemd timer 执行确定性任务，并留下持久回执。

## 1. 前置条件

ZAO-01 已验收，`bot_profiles`、`bot_routines`、`bot_id` 归属与 Bot 能力上限可用。
开始前阅读当前实现，不假设任务书中的表名与 ZAO-01 完全一致；以 ADR-061 的不变量为准。

## 2. 交付范围

### 数据与调度

- 为 routine 增加下一次/上次运行、状态与配置 revision；
- 新增 routine 执行回执，记录任务、Bot、配置/策略 revision、执行与投递状态；
- 复用现有 `tick_once`，不新增常驻循环；
- 同一 occurrence 的抢占必须是数据库条件更新/事务，不靠进程内 bool；
- 进程重启后 queued/running 的终态处理与 ADR-042 一致；
- 时区变化重算 next_run_at，迟到/重叠/失败语义按 ADR-061。

### 任务执行

第一版只允许：

- `host_inspect`：固定只读采集与摘要，不调用模型；
- `site_backup`：复用现有剧本与权限；
- `db_dump`：复用现有剧本、`{timestamp}` 与敏感参数规则。

禁止：

- 自然语言 instruction 进入模型或 shell；
- 任意命令、脚本、SQL、路径；
- 危险/敏感/再认证剧本；
- 自动升级、防火墙、SSH、站点/数据库删除；
- 模型自由工具调用。

### API 与 Web

- routine 响应增加 next/last/status 与 `execution_supported=true`；
- 启用前展示任务类型与影响；
- 回执列表只读，按 Bot/routine 授权；
- 执行与通知结果分开显示；
- Bot 归档自动停用 routine；删除 routine 保留回执；
- 通知失败不重跑任务，payload 不含敏感日志。

## 3. 允许修改

- `crates/core/src/db.rs`、相关 model；
- `crates/server/src/scheduler.rs`、Bot routine 路由、必要的 alerting/notifier 接缝；
- Bot 工作区 routine UI 与相关测试；
- 对应 ADR/使用手册。

不得修改：无关运维接口、生产部署、密码库、设备身份、主控/被控。

## 4. 验收

- 创建/更新/立即执行/tick 两侧 allowlist 与参数校验；
- 并发 tick 只执行一次，重复信号无副作用；
- 迟到、重叠、失败、重启不补跑/不重复；
- 归档/删除/提权/参数篡改负测；
- 时区变化与执行/通知分离；
- 回执在 routine 删除后仍可审计；
- 前端启用/暂停/历史/错误与未激活不请求。

测试按分级执行：相关 core/server crate、受影响 Bot 前端测试与 tsc；
不跑完整运维冒烟、不打包、不部署。交付实际命令、数量、退出码与未验证项。
