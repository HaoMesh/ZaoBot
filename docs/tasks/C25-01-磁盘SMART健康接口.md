# C25-01：磁盘 SMART 健康只读接口

> 状态：**已完成**。Cycle 25，2026-12-05。
> 范围：`crates/server/src/routes_disks.rs`、路由注册、测试。**只读，不写盘、不装包、不执行自检。**

## 0. 目标

新增 `GET /api/disks/health`，用固定 argv 的 `lsblk` 枚举整盘，再逐盘 `smartctl -aj`，
归一化 ATA / NVMe 健康字段。没有 `smartctl` 时返回 `available=false` + 安装提示，
**不能把未知显示成健康**。

## 1. 接口契约

```json
{
  "available": true,
  "note": "",
  "checked": 2,
  "truncated": false,
  "devices": [
    {
      "name": "sda",
      "path": "/dev/sda",
      "model": "Samsung SSD 870",
      "serial": "S...",
      "size": "500G",
      "tran": "sata",
      "health": "passed",          // passed | failed | unknown
      "temperature_c": 35,
      "power_on_hours": 1234,
      "reallocated_sectors": 0,
      "pending_sectors": 2,
      "uncorrectable_sectors": 1,
      "percentage_used": null,     // NVMe
      "media_errors": null,        // NVMe
      "note": ""
    }
  ]
}
```

- `available=false`：`smartctl` 不存在/不可执行，或 `lsblk` 失败；`note` 给用户可读说明；
  若设备列表已枚举，devices 仍返回、`health=unknown`，不隐藏。
- `note` 里安装提示：`未安装 smartmontools；可执行 apt install smartmontools 后刷新`。
- 每盘最多 8 块；更多时只查前 8 块并 `truncated=true`、top note 说明。
- 只读：无写端点、无自检（不加 `-t`）、不装包、不改盘。
- 无查询参数；未登录 401，写方法 405，编造子路径 404。

## 2. 实现

- 路由文件 `routes_disks.rs`（或同文件新 handler）；在 `lib.rs` 注册 `/api/disks/health`。
- `lsblk -J -d -o NAME,PATH,TYPE,MODEL,SERIAL,SIZE,TRAN`（固定 argv，5s）：
  只保留 `type=="disk"`；跳过 loop/rom/zram/swap/空 path。
  设备 `path` 必须以 `/dev/` 开头，拒绝 `..`；用 `tokio::fs::canonicalize` 后再检查
  仍以 `/dev/` 开头，否则该盘未知/跳过。
- 每盘 `smartctl -aj <path>`（固定 argv，5s，无 shell；**不传用户 `-d`**）。
  - 子进程非 0 但 stdout 是有效 JSON：仍解析，per-device note「SMART 命令返回非零，已读取部分数据」。
  - JSON 无效/缺失：`health=unknown` + note「无法解析 smartctl 输出」。
  - 首个 `Unavailable`（未安装）→ `available=false`；后续设备仍标记 unknown，不再反复 spawn。
  - `Command`/超时 → 该盘 unknown + note；不影响其它盘。
- 解析：
  - `smart_status.passed` bool → passed/failed；缺失 → unknown。
  - `model_name` / `serial_number`；回退 lsblk 的 model/serial。
  - `temperature.current` 或 `nvme_smart_health_information_log.temperature`。
  - `power_on_time.hours` 或 NVMe 的 `power_on_hours`。
  - ATA `ata_smart_attributes.table` 中 id 5/197/198 的 `raw.value`（数字或字符串）。
  - NVMe `percentage_used`、`media_errors`。
  - per-device note 只给泛化说明；**不返回完整 SMART JSON、不返回 stderr/宿主路径**。
- 不做服务端缓存；前端 staleTime 60s。`spawn_blocking` 不需要（全程 tokio 命令）。
- 失败形状与 `/api/disks` 一致：鉴权失败 401、方法 405、未知路径 404；不把上游 stderr 带进响应。

## 3. 测试（server）

用 `MockRunner`（`stub_ok` / `stub_args` / `stub_seq`）：
1. ATA 盘（`smart_status.passed=true`、温度 35、通电 1234、坏扇区 0/2/1）→ 正常字段。
2. NVMe 盘（passed、percentage_used 3、media_errors 0、温度 40、power_on_hours 500）→ 正常字段。
3. `lsblk` 有 loop/rom/分区 → 只保留 disk。
4. 没有 smartctl 桩 → `available=false`、devices 仍显示、note 含安装提示；**运行器只调用 lsblk，不调用 shell**。
5. smartctl 非 0 + 有效 JSON → 字段保留 + note。
6. 坏 JSON → unknown + note；超时/Command 错误 → unknown。
7. lsblk 失败 → `available=false`、devices 空、200。
8. 401 / 405 / 404；`runner.calls()` 断言只有 `lsblk ...` 与 `smartctl -aj /dev/...`，无 `sh -c`/`;`。
9. 设备超过 8 块 → truncated true，只查 8 次。

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter disks
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server
```

报告：handler/解析器最终代码位置、测试名与计数、命令尾部、任何偏离。不要贴大段代码。
