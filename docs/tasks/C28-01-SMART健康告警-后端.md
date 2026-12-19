# C28-01：SMART 健康/温度告警（后端）

> 状态：**已完成**。Cycle 28，2026-12-06。
> 范围：`routes_disks.rs`（抽探测）、`alerting.rs`、`lib.rs/CLI` 的 spawn 调用与测试。
> **只读；不改盘、不装包、不做 SMART 自检。**

## 0. 目标

C25 已有 `GET /api/disks/health`，但只在页面打开时看。本轮把它接入现有告警规则：
- `disk_health`：有任一磁盘 `health=failed` → 1；全部已知通过/未知 → 0；
  `smartctl` 缺失或所有盘 unknown → **无样本**，不告警。
- `disk_temp`：取所有可读盘的最高温度；无温度样本 → 无样本。
- 扫描最多每 15 分钟一次；只在存在对应规则时探测；最多 8 盘/5s 超时（复用 C25）。
- 不新建外部通知器；复用 `alerting.rs` 规则/事件/冷却。

## 1. 抽取探测

- 把 `routes_disks::health` 的探测主体抽成
  `pub async fn probe_health(runner: &Arc<dyn CommandRunner>) -> Value`，返回与
  `/api/disks/health` 相同的 `{available,note,checked,truncated,devices}`；
  handler 只调用它，行为不变。
- 保持 C25 的固定 argv、超时、canonicalize、ATA/NVMe 归一化与 Kelvin 转换。

## 2. 告警指标

`MetricKind` 增加 `DiskHealth`/`DiskTemp`：
- parse：`disk_health` / `disk_temp`；label：「磁盘健康」「磁盘温度」。
- `is_event` false；`value()` 对它们返回 0（不会走采样点路径）。
- `evaluate` 在这两类指标时走专用分支（不读 metrics 表）：
  - 通过 `self.health_snapshot(now).await` 取探测；`runner` 缺失/不可用 → `Ok(None)` 跳过本轮；
  - DiskHealth：devices 中任一 health=="failed" → 1；否则若有任一 health=="passed" →0；
    全部 unknown/无设备 → None；
  - DiskTemp：所有 `temperature_c` 数字的最大值；无 → None；
  - `matches_condition(rule, &[value])`。
- `Evaluator` 增加 `runner: Option<Arc<dyn CommandRunner>>` 与
  `health_cache: tokio::sync::Mutex<Option<(i64, Value)>>`；缓存 TTL **900s**。
  `Evaluator::new` 保持签名（runner=None），新增 `with_runner`；`system(...)` 增加 runner 参数；
  `alerting::spawn` 传 `state.runner.clone()`。
- 文案：
  - `fmt_value`：DiskHealth 1→「存在失败磁盘」、0→「全部通过」；DiskTemp `{:.1}°C`。
  - `fmt_threshold`：DiskHealth `{:.0}`（0）；DiskTemp `{:.1}°C`。
  - advice：检查 SMART 失败盘/迁移数据；温度检查散热，HDD 55°C、NVMe 70°C 为保守起点。
  - resolved：DiskHealth/DiskTemp 用当前值，不用 peak（与 cert 同分支）。

## 3. 安全/边界

- 只在有 disk 规则时探测；缓存 15 分钟，避免每分钟 smartctl。
- `smartctl` 缺失/不可用 → 无样本，不产生告警；unknown 不算失败。
- 不读序列号进告警文本；事件只写设备名/聚合值。
- 不新增写操作/自检/装包；不引入 cron/外部请求。

## 4. 测试

- `probe_health` 抽取后 C25 测试全部保持通过。
- 告警：health 0→1 pending→firing→0 resolved；unknown/缺工具无样本不迁移；
  temp 阈值触发/恢复；缓存 900s 内只探测一次；多规则共用快照；无 runner 跳过。
- 文案与事件值；固定 argv/无 shell 断言。
- `devbox.py test -p zaobot-server --filter alert`、`--filter disks`、fmt-check、clippy。

报告：探测/缓存/指标位置、测试计数、命令尾部、偏离。不要贴大段代码。
