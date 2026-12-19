//! 磁盘与挂载只读接口（M22-05 / 磁盘管理）。
//!
//! ```text
//! GET /api/disks         → { mounts, skipped_pseudo_fs, items: [...] }
//! GET /api/disks/devices → { items: [...], note: "..." }
//! GET /api/disks/health  → { available, note, checked, truncated, devices: [...] }
//! ```
//!
//! **两个接口都是只读的，没有写端点。** 排序 / 过滤全在前端做；挂载 / 卸载 /
//! 更改挂载点只走内置剧本（`/api/playbooks/disk_*/run`），格式化 / 分区 /
//! fsck 在任何地方都不提供。
//!
//! - `/api/disks` 数据来自 `zaobot-tools` 的既有只读工具 `disk_usage`：
//!   容量与可移动标记来自 `sysinfo`；`read_only` / `options` 来自只读的
//!   `/proc/self/mounts`；inode 来自 Unix `statvfs`，失败时字段为 null
//!   （不伪造 0）；total 为 0 的伪文件系统仍按既有逻辑跳过。
//! - `/api/disks/devices` 用固定的 `lsblk -J -o ...` argv（5 秒超时、无 shell）
//!   列出可挂载块设备；只保留 `part` / `lvm` / `crypt`，跳过整盘、loop、
//!   rom、swap 与空文件系统。`lsblk` 不可用时返回 200 + 空列表 + note，
//!   不把宿主机错误变成页面 500。
//! - `/api/disks/health` 用固定的 `lsblk -J -d ...` argv（5 秒超时）枚举整盘，
//!   再逐盘执行固定 argv 的 `smartctl -aj <path>`（5 秒超时、无 shell）。
//!   只读，不传 `-t`、不执行自检、不装包。`smartctl` 不存在时 `available=false`
//!   并给出安装提示，绝不把未知状态显示成健康。
//!
//! `disk_usage` 的 `Unavailable` / `Internal` / `Command` 一律映射成 502
//! 泛化文案，原始 stderr 只进面板日志；响应体不出现宿主路径或命令原文。
//! `BadArgs` 是 400（正常请求不可能触发，工具参数固定为 `{}`）。

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use zaobot_tools::{CmdSpec, CommandRunner, ToolError};

use crate::auth::AuthUser;
use crate::state::AppState;

/// `lsblk` 的设备列。顺序固定，解析按 JSON 字段名而不是位置。
const LSBLK_ARGS: &[&str] = &[
    "-J",
    "-o",
    "NAME,PATH,TYPE,FSTYPE,LABEL,UUID,SIZE,MOUNTPOINT,RO",
];
/// 块设备列表的上游超时；`lsblk` 正常在毫秒级返回。
const LSBLK_TIMEOUT: Duration = Duration::from_secs(5);
/// `lsblk` 不可用时的说明。原始 stderr 只进日志，不进响应。
const LSBLK_UNAVAILABLE_NOTE: &str =
    "lsblk 不可用或返回了无法解析的结果，暂时无法列出可挂载设备；已挂载的挂载点仍可查看。";

/// 健康页的 `lsblk` 列。`-d` 只列整盘，分区/loop/rom 由类型与名字再过滤一次。
const HEALTH_LSBLK_ARGS: &[&str] = &["-J", "-d", "-o", "NAME,PATH,TYPE,MODEL,SERIAL,SIZE,TRAN"];
/// `lsblk` / `smartctl` 的统一超时；两者正常都在秒级内返回。
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
/// 最多查询的整盘数量。超过时只查前 8 块并在顶层 note 说明。
const MAX_HEALTH_DISKS: usize = 8;
/// `smartctl` 缺失时的安装提示（任务契约里的原文）。
const SMARTCTL_MISSING_NOTE: &str = "未安装 smartmontools；可执行 apt install smartmontools 后刷新";
/// 健康页枚举整盘失败时的说明。
const HEALTH_LSBLK_FAILED_NOTE: &str =
    "lsblk 不可用或返回了无法解析的结果，暂时无法获取磁盘健康状态。";
/// 超过查询上限时的顶层说明。
const HEALTH_TRUNCATED_NOTE: &str = "磁盘数量超过 8 块，仅检查了前 8 块。";
/// 子进程非 0 但 stdout 仍是有效 JSON 时的单盘说明。
const SMARTCTL_NONZERO_NOTE: &str = "SMART 命令返回非零，已读取部分数据";
/// smartctl 输出无法解析时的单盘说明。
const SMARTCTL_BAD_JSON_NOTE: &str = "无法解析 smartctl 输出";
/// 有效 JSON 但缺少 `smart_status` 时的单盘说明（不把未知当成健康）。
const SMARTCTL_NO_STATUS_NOTE: &str = "设备未提供 SMART 健康状态";
/// 执行器报错（超时 / 命令启动失败）时的单盘说明。
const SMARTCTL_FAILED_NOTE: &str = "SMART 查询失败或超时";

/// 磁盘接口专用错误。形状与 `ApiError` 一致（`{error, hint?}`）。
#[derive(Debug)]
pub struct DisksError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl DisksError {
    fn new(status: StatusCode, message: impl Into<String>, hint: Option<&str>) -> Self {
        Self {
            status,
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message, None)
    }

    fn upstream_failure() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "查询磁盘信息失败",
            Some("详情已记入面板日志"),
        )
    }

    /// 工具错误 → HTTP。只有 `BadArgs` 是 400；其余后端失败统一 502，
    /// 不把工具原文（stderr / 宿主路径）带进响应。
    fn from_tool(err: ToolError) -> Self {
        match err {
            ToolError::BadArgs(msg) => Self::bad_request(format!("参数不合法：{msg}")),
            ToolError::Unavailable(msg) => {
                tracing::warn!(error = msg, "磁盘查询暂时不可用");
                Self::upstream_failure()
            }
            ToolError::Command { program, reason } => {
                tracing::warn!(program, reason, "只读磁盘工具执行失败");
                Self::upstream_failure()
            }
            ToolError::Internal(msg) | ToolError::PermissionDenied(msg) => {
                tracing::error!(error = msg, "磁盘接口内部错误");
                Self::upstream_failure()
            }
            ToolError::Unknown(name) => {
                tracing::error!(tool = name, "磁盘接口调用了未注册的工具");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "内部错误",
                    Some("详情已记入面板日志"),
                )
            }
        }
    }
}

impl IntoResponse for DisksError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

type DisksResult<T> = std::result::Result<T, DisksError>;

/// 从工具结果里取出固定的三个字段。缺字段 / 类型不对说明工具契约被破坏，
/// 按采集失败处理（502），不编造空列表。
fn shape_of(data: Value) -> DisksResult<Value> {
    let Some(obj) = data.as_object() else {
        tracing::error!("disk_usage 返回的不是 JSON 对象");
        return Err(DisksError::upstream_failure());
    };
    let Some(mounts) = obj.get("mounts").and_then(Value::as_u64) else {
        tracing::error!("disk_usage 返回缺少 mounts 数字");
        return Err(DisksError::upstream_failure());
    };
    let Some(skipped) = obj.get("skipped_pseudo_fs").and_then(Value::as_u64) else {
        tracing::error!("disk_usage 返回缺少 skipped_pseudo_fs 数字");
        return Err(DisksError::upstream_failure());
    };
    let Some(items) = obj.get("items").and_then(Value::as_array) else {
        tracing::error!("disk_usage 返回缺少 items 数组");
        return Err(DisksError::upstream_failure());
    };
    Ok(json!({
        "mounts": mounts,
        "skipped_pseudo_fs": skipped,
        "items": items,
    }))
}

/// `GET /api/disks`。固定无参数调用，避免任何参数在下一次采集前漏校验。
pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> DisksResult<Json<Value>> {
    let data = state
        .tools
        .call("disk_usage", "{}")
        .await
        .map_err(DisksError::from_tool)?;
    Ok(Json(shape_of(data)?))
}

/// `GET /api/disks/devices`：固定 argv 的只读 `lsblk`。
///
/// 失败不是 HTTP 错误：前端仍要显示已挂载列表与挂载/卸载入口。note 只给
/// 用户能理解的泛化说明，stderr 只进面板日志。
pub async fn devices(State(state): State<AppState>, AuthUser(_): AuthUser) -> Json<Value> {
    let spec = CmdSpec::new("lsblk")
        .args(LSBLK_ARGS.iter().copied())
        .timeout(LSBLK_TIMEOUT);
    let parsed = match state.runner.exec(spec).await {
        Ok(out) if out.success() => match parse_lsblk(&out.stdout) {
            Some(items) => Ok(items),
            None => {
                tracing::warn!("lsblk 返回的 JSON 不符合预期，设备列表按不可用处理");
                Err(())
            }
        },
        Ok(out) => {
            tracing::warn!(
                code = out.code,
                stderr = %out.stderr.lines().next().unwrap_or(""),
                "lsblk 执行失败"
            );
            Err(())
        }
        Err(err) => {
            tracing::warn!(error = %err, "lsblk 不可用");
            Err(())
        }
    };

    match parsed {
        Ok(items) => Json(json!({ "items": items, "note": "" })),
        Err(()) => Json(json!({ "items": [], "note": LSBLK_UNAVAILABLE_NOTE })),
    }
}

/// 探测磁盘健康快照：整盘枚举 + 逐盘 `smartctl -aj`，只读。
///
/// 返回与 `GET /api/disks/health` 相同的
/// `{available, note, checked, truncated, devices}`。页面与告警评估器
/// （`alerting.rs` 的 `disk_health` / `disk_temp`）共用这一份口径，
/// 不在两处各写一套解析。
///
/// 工具缺失或 `lsblk` 失败时仍返回结构完整的 Value：调用方按
/// `available=false` 或全 unknown 判定「无样本」，不把未知当成健康。
/// 响应里不出现 stderr、完整 SMART JSON 或宿主路径。
///
/// 固定 argv、5 秒超时、最多 8 盘；不传 `-t`、不执行自检、不装包。
pub async fn probe_health(runner: &Arc<dyn CommandRunner>) -> Value {
    let spec = CmdSpec::new("lsblk")
        .args(HEALTH_LSBLK_ARGS.iter().copied())
        .timeout(HEALTH_TIMEOUT);
    let disks = match runner.exec(spec).await {
        Ok(out) if out.success() => match parse_health_lsblk(&out.stdout) {
            Some(disks) => disks,
            None => {
                tracing::warn!("lsblk -J -d 返回的 JSON 不符合预期，健康状态按不可用处理");
                return health_lsblk_failed();
            }
        },
        Ok(out) => {
            tracing::warn!(
                code = out.code,
                stderr = %out.stderr.lines().next().unwrap_or(""),
                "lsblk -J -d 执行失败"
            );
            return health_lsblk_failed();
        }
        Err(err) => {
            tracing::warn!(error = %err, "lsblk 不可用，无法获取磁盘健康状态");
            return health_lsblk_failed();
        }
    };

    let truncated = disks.len() > MAX_HEALTH_DISKS;
    let mut available = true;
    let mut smartctl_missing = false;
    let mut devices = Vec::new();

    for disk in disks.into_iter().take(MAX_HEALTH_DISKS) {
        let Some(real) = safe_device_path(&disk.path).await else {
            devices.push(unknown_device(
                &disk,
                "设备路径不在 /dev 下或无法解析，已跳过 SMART 查询",
            ));
            continue;
        };
        if smartctl_missing {
            // 首个 Unavailable 已经确认未安装，后续不再反复 spawn。
            devices.push(unknown_device(
                &disk,
                "未安装 smartmontools，无法读取 SMART 状态",
            ));
            continue;
        }

        let spec = CmdSpec::new("smartctl")
            .arg("-aj")
            .arg(real.to_string_lossy().into_owned())
            .timeout(HEALTH_TIMEOUT);
        match runner.exec(spec).await {
            Ok(out) => {
                let mut device = unknown_device(&disk, "");
                match parse_smartctl(&out.stdout) {
                    Some(fields) => {
                        let passed = fields.passed;
                        apply_smart_fields(&mut device, fields);
                        device["note"] = json!(if !out.success() {
                            SMARTCTL_NONZERO_NOTE
                        } else if passed.is_none() {
                            SMARTCTL_NO_STATUS_NOTE
                        } else {
                            ""
                        });
                    }
                    None => {
                        device["note"] = json!(SMARTCTL_BAD_JSON_NOTE);
                    }
                }
                devices.push(device);
            }
            Err(ToolError::Unavailable(reason)) => {
                tracing::warn!(reason, "smartctl 不可用");
                available = false;
                smartctl_missing = true;
                devices.push(unknown_device(
                    &disk,
                    "未安装 smartmontools，无法读取 SMART 状态",
                ));
            }
            Err(err) => {
                // 超时 / 命令错误只影响这一块盘，available 仍表示「工具在」。
                tracing::warn!(error = %err, "SMART 健康查询失败");
                devices.push(unknown_device(&disk, SMARTCTL_FAILED_NOTE));
            }
        }
    }

    let checked = devices.len();
    let mut notes = Vec::new();
    if smartctl_missing {
        notes.push(SMARTCTL_MISSING_NOTE);
    }
    if truncated {
        notes.push(HEALTH_TRUNCATED_NOTE);
    }
    json!({
        "available": available,
        "note": notes.join(" "),
        "checked": checked,
        "truncated": truncated,
        "devices": devices,
    })
}

/// `GET /api/disks/health`：整盘枚举 + 逐盘 `smartctl -aj`，只读。
///
/// 工具缺失或 `lsblk` 失败时仍返回 200：前端要能显示「未知」和安装提示，
/// 而不是一个 500。探测主体在 [`probe_health`]，告警评估器复用同一份快照。
pub async fn health(State(state): State<AppState>, AuthUser(_): AuthUser) -> Json<Value> {
    Json(probe_health(&state.runner).await)
}

/// `lsblk` 失败时的固定响应：空列表 + 泛化说明（调用方包成 200）。
fn health_lsblk_failed() -> Value {
    json!({
        "available": false,
        "note": HEALTH_LSBLK_FAILED_NOTE,
        "checked": 0,
        "truncated": false,
        "devices": [],
    })
}

/// `smartctl -J` 里我们关心的字段。全部可缺失；缺失就是 `None` / unknown，
/// 不补 0、不伪造健康。
#[derive(Debug, Default)]
struct SmartFields {
    passed: Option<bool>,
    model: Option<String>,
    serial: Option<String>,
    temperature_c: Option<i64>,
    power_on_hours: Option<i64>,
    reallocated_sectors: Option<i64>,
    pending_sectors: Option<i64>,
    uncorrectable_sectors: Option<i64>,
    percentage_used: Option<i64>,
    media_errors: Option<i64>,
}

/// 整盘枚举解析结果。
struct DiskEntry {
    name: String,
    path: String,
    model: String,
    serial: String,
    size: String,
    tran: String,
}

/// 解析 `lsblk -J -d`。只保留整盘；loop / rom / zram 即使被标成 `disk`
/// 也按名字排除。路径必须落在 `/dev/` 下且不含 `..`。
fn parse_health_lsblk(stdout: &str) -> Option<Vec<DiskEntry>> {
    let root: Value = serde_json::from_str(stdout).ok()?;
    let nodes = root.get("blockdevices")?.as_array()?;
    let mut disks = Vec::new();
    for node in nodes {
        let Some(obj) = node.as_object() else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("disk") {
            continue;
        }
        let Some(name) = non_empty_str(obj, "name") else {
            continue;
        };
        if is_pseudo_disk(&name) {
            continue;
        }
        let Some(path) = non_empty_str(obj, "path") else {
            continue;
        };
        if !is_safe_dev_path(&path) {
            continue;
        }
        disks.push(DiskEntry {
            name,
            path,
            model: non_empty_str(obj, "model").unwrap_or_default(),
            serial: non_empty_str(obj, "serial").unwrap_or_default(),
            size: non_empty_str(obj, "size").unwrap_or_default(),
            tran: non_empty_str(obj, "tran").unwrap_or_default(),
        });
    }
    Some(disks)
}

/// loop / zram / rom 等不是物理整盘。部分 util-linux 版本会把 zram 标成 disk。
fn is_pseudo_disk(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["loop", "zram", "sr"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// 语法上只接受 `/dev/` 下的路径，且拒绝 `..` 与 NUL。
fn is_safe_dev_path(raw: &str) -> bool {
    raw.starts_with("/dev/") && !raw.contains('\0') && !raw.split('/').any(|part| part == "..")
}

/// 先做语法检查，再 canonicalize；解析结果必须仍在 `/dev/` 下，
/// 否则该盘按未知处理（符号链接不能把查询带出 /dev）。
async fn safe_device_path(raw: &str) -> Option<std::path::PathBuf> {
    if !is_safe_dev_path(raw) {
        return None;
    }
    let real = tokio::fs::canonicalize(raw).await.ok()?;
    let real_text = real.to_string_lossy();
    if is_safe_dev_path(&real_text) {
        Some(real)
    } else {
        None
    }
}

/// 解析 `smartctl -aj` 的 stdout。非对象 JSON、坏 JSON 返回 None。
/// 有效 JSON 但字段缺失是合法的：交给 `SmartFields` 的默认值。
fn parse_smartctl(stdout: &str) -> Option<SmartFields> {
    let root: Value = serde_json::from_str(stdout).ok()?;
    if !root.is_object() {
        return None;
    }
    let (reallocated_sectors, pending_sectors, uncorrectable_sectors) = ata_raw_values(&root);
    Some(SmartFields {
        passed: root
            .pointer("/smart_status/passed")
            .and_then(Value::as_bool),
        model: non_empty_value_str(root.get("model_name")),
        serial: non_empty_value_str(root.get("serial_number")),
        temperature_c: value_i64(root.pointer("/temperature/current")).or_else(|| {
            value_i64(root.pointer("/nvme_smart_health_information_log/temperature"))
                .map(nvme_kelvin_to_celsius)
        }),
        power_on_hours: value_i64(root.pointer("/power_on_time/hours")).or_else(|| {
            value_i64(root.pointer("/nvme_smart_health_information_log/power_on_hours"))
        }),
        reallocated_sectors,
        pending_sectors,
        uncorrectable_sectors,
        percentage_used: value_i64(
            root.pointer("/nvme_smart_health_information_log/percentage_used"),
        ),
        media_errors: value_i64(root.pointer("/nvme_smart_health_information_log/media_errors")),
    })
}

/// ATA 属性表里的 id 5（重分配）/ 197（待定）/ 198（不可修正）。
/// `raw.value` 在不同 smartctl 版本里可能是数字或字符串。
fn ata_raw_values(root: &Value) -> (Option<i64>, Option<i64>, Option<i64>) {
    let Some(table) = root
        .pointer("/ata_smart_attributes/table")
        .and_then(Value::as_array)
    else {
        return (None, None, None);
    };
    let mut values = (None, None, None);
    for attr in table {
        let Some(id) = value_i64(attr.get("id")) else {
            continue;
        };
        let value = value_i64(attr.pointer("/raw/value"));
        match id {
            5 => values.0 = value,
            197 => values.1 = value,
            198 => values.2 = value,
            _ => {}
        }
    }
    values
}

/// NVMe 日志里的 `temperature` 以 Kelvin 为单位（如 313）。大于等于 200
/// 时按 Kelvin 转 Celsius；也兼容已经是 °C 的旧值，不做二次换算。
fn nvme_kelvin_to_celsius(value: i64) -> i64 {
    if value >= 200 { value - 273 } else { value }
}

/// 数字或数字字符串 → i64。缺失 / 无法解析 / 非数字都返回 None。
fn value_i64(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    if let Some(n) = value.as_u64() {
        return i64::try_from(n).ok();
    }
    if let Some(text) = value.as_str() {
        return text.trim().parse::<i64>().ok();
    }
    value.as_f64().map(|n| n.round() as i64)
}

fn non_empty_value_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 单盘的基础形状：lsblk 字段 + 全 null 的健康字段 + unknown。
fn unknown_device(disk: &DiskEntry, note: &str) -> Value {
    json!({
        "name": disk.name,
        "path": disk.path,
        "model": disk.model,
        "serial": disk.serial,
        "size": disk.size,
        "tran": disk.tran,
        "health": "unknown",
        "temperature_c": null,
        "power_on_hours": null,
        "reallocated_sectors": null,
        "pending_sectors": null,
        "uncorrectable_sectors": null,
        "percentage_used": null,
        "media_errors": null,
        "note": note,
    })
}

/// 把 smartctl 字段合入单盘响应；smartctl 的 model / serial 优先于 lsblk。
fn apply_smart_fields(device: &mut Value, fields: SmartFields) {
    device["health"] = json!(match fields.passed {
        Some(true) => "passed",
        Some(false) => "failed",
        None => "unknown",
    });
    if let Some(model) = fields.model {
        device["model"] = json!(model);
    }
    if let Some(serial) = fields.serial {
        device["serial"] = json!(serial);
    }
    set_optional(device, "temperature_c", fields.temperature_c);
    set_optional(device, "power_on_hours", fields.power_on_hours);
    set_optional(device, "reallocated_sectors", fields.reallocated_sectors);
    set_optional(device, "pending_sectors", fields.pending_sectors);
    set_optional(
        device,
        "uncorrectable_sectors",
        fields.uncorrectable_sectors,
    );
    set_optional(device, "percentage_used", fields.percentage_used);
    set_optional(device, "media_errors", fields.media_errors);
}

fn set_optional(device: &mut Value, key: &str, value: Option<i64>) {
    if let Some(value) = value {
        device[key] = json!(value);
    }
}

/// 解析 `lsblk -J`。顶层结构缺失、字段类型不对时返回 None；个别节点缺字段
/// 只跳过该节点。递归 `children`：默认 `lsblk` 会把分区挂在整盘下面。
fn parse_lsblk(stdout: &str) -> Option<Vec<Value>> {
    let root: Value = serde_json::from_str(stdout).ok()?;
    let devices = root.get("blockdevices")?.as_array()?;
    let mut out = Vec::new();
    for node in devices {
        collect_mountable(node, &mut out);
    }
    Some(out)
}

fn collect_mountable(node: &Value, out: &mut Vec<Value>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    // 先递归 children：整盘（disk）本身不要，但它的分区要。
    if let Some(children) = obj.get("children").and_then(Value::as_array) {
        for child in children {
            collect_mountable(child, out);
        }
    }

    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return;
    };
    if !matches!(kind, "part" | "lvm" | "crypt") {
        return;
    }
    let Some(name) = non_empty_str(obj, "name") else {
        return;
    };
    let Some(path) = non_empty_str(obj, "path") else {
        return;
    };
    if !path.starts_with("/dev/") {
        return;
    }
    let Some(fstype) = non_empty_str(obj, "fstype") else {
        return;
    };
    if fstype.eq_ignore_ascii_case("swap") {
        return;
    }

    out.push(json!({
        "name": name,
        "path": path,
        "type": kind,
        "fstype": fstype,
        "label": obj.get("label").and_then(Value::as_str).unwrap_or(""),
        "uuid": obj.get("uuid").and_then(Value::as_str).unwrap_or(""),
        "size": obj.get("size").and_then(Value::as_str).unwrap_or(""),
        "mountpoint": obj.get("mountpoint").and_then(Value::as_str).unwrap_or(""),
        "read_only": read_only_of(obj.get("ro")),
    }));
}

fn non_empty_str(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `ro` 在 lsblk JSON 里可能是布尔，也可能是 "0"/"1"（取决于 util-linux 版本）。
/// 缺失或无法识别时返回 null——不把未知伪造成可写。
fn read_only_of(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(v) => Some(*v),
        Value::Number(n) => n.as_u64().and_then(|v| match v {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }),
        Value::String(s) => match s.trim() {
            "0" | "false" => Some(false),
            "1" | "true" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        state_with(name, Arc::new(MockRunner::new()))
    }

    fn state_with(name: &str, runner: Arc<dyn zaobot_tools::CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        // disk_usage 直接读 sysinfo / proc / statvfs；runner 只是 AppState 的
        // 既有依赖，这里放桩，确保测试不会碰宿主命令。
        AppState::for_test(cfg, db).with_runner(runner)
    }

    const LSBLK_FIXTURE: &str = r#"{
      "blockdevices": [
        {
          "name": "sda", "path": "/dev/sda", "type": "disk", "fstype": null,
          "label": null, "uuid": null, "size": "100G", "mountpoint": null, "ro": false,
          "children": [
            {
              "name": "sda1", "path": "/dev/sda1", "type": "part", "fstype": "ext4",
              "label": "root", "uuid": "uuid-root", "size": "99G", "mountpoint": "/", "ro": false
            },
            {
              "name": "sda2", "path": "/dev/sda2", "type": "part", "fstype": "swap",
              "label": "swap", "uuid": "uuid-swap", "size": "1G", "mountpoint": "[SWAP]", "ro": false
            }
          ]
        },
        {
          "name": "sdb1", "path": "/dev/sdb1", "type": "part", "fstype": "vfat",
          "label": null, "uuid": null, "size": "32G", "mountpoint": null, "ro": true
        },
        {
          "name": "loop0", "path": "/dev/loop0", "type": "loop", "fstype": "squashfs",
          "label": null, "uuid": null, "size": "64M", "mountpoint": null, "ro": false
        },
        {
          "name": "dm-0", "path": "/dev/dm-0", "type": "lvm", "fstype": "xfs",
          "label": "data", "uuid": "uuid-lvm", "size": "500G", "mountpoint": "/srv/data", "ro": false
        },
        {
          "name": "crypt0", "path": "/dev/mapper/crypt0", "type": "crypt", "fstype": "ext4",
          "label": "", "uuid": "uuid-crypt", "size": "200G", "mountpoint": "", "ro": "1"
        },
        {
          "name": "sr0", "path": "/dev/sr0", "type": "rom", "fstype": "iso9660",
          "label": null, "uuid": null, "size": "1G", "mountpoint": null, "ro": false
        },
        {
          "name": "sdc", "path": "/dev/sdc", "type": "disk", "fstype": "",
          "label": null, "uuid": null, "size": "2T", "mountpoint": null, "ro": false
        },
        {
          "name": "sdd1", "path": "/dev/sdd1", "type": "part", "fstype": null,
          "label": null, "uuid": null, "size": "10G", "mountpoint": null, "ro": false
        }
      ]
    }"#;

    // ---------- 设备列表 ----------

    #[tokio::test]
    async fn devices_filters_mountable_block_devices_and_keeps_raw_fields() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "lsblk",
            &["-J"],
            zaobot_tools::CmdOutput::ok(LSBLK_FIXTURE),
        ));
        let state = state_with("disks-devices", mock.clone());
        let Json(v) = devices(State(state), auth()).await;
        let items = v["items"].as_array().expect("items 必须是数组");

        let names: Vec<&str> = items.iter().filter_map(|i| i["name"].as_str()).collect();
        assert_eq!(names, vec!["sda1", "sdb1", "dm-0", "crypt0"]);

        let root = &items[0];
        assert_eq!(root["path"], "/dev/sda1");
        assert_eq!(root["type"], "part");
        assert_eq!(root["fstype"], "ext4");
        assert_eq!(root["label"], "root");
        assert_eq!(root["uuid"], "uuid-root");
        assert_eq!(root["size"], "99G");
        assert_eq!(root["mountpoint"], "/");
        assert_eq!(root["read_only"], false);

        let usb = &items[1];
        assert_eq!(usb["label"], "");
        assert_eq!(usb["uuid"], "");
        assert_eq!(usb["mountpoint"], "");
        assert_eq!(usb["read_only"], true);

        let crypt = &items[3];
        assert_eq!(crypt["path"], "/dev/mapper/crypt0");
        assert_eq!(crypt["read_only"], true);

        // 固定 argv + 5 秒超时，且没有 shell。
        let specs = mock.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].program, "lsblk");
        assert_eq!(
            specs[0].args,
            vec![
                "-J",
                "-o",
                "NAME,PATH,TYPE,FSTYPE,LABEL,UUID,SIZE,MOUNTPOINT,RO"
            ]
        );
        assert_eq!(specs[0].timeout, Duration::from_secs(5));
        assert!(v["note"].as_str().unwrap_or_default().is_empty());
    }

    #[tokio::test]
    async fn devices_returns_note_not_500_when_lsblk_fails_or_is_missing() {
        for mock in [
            Arc::new(MockRunner::new().stub(
                "lsblk",
                zaobot_tools::CmdOutput::fail(1, "lsblk: not permitted"),
            )),
            Arc::new(MockRunner::new()),
            Arc::new(MockRunner::new().stub_ok("lsblk", "not json")),
        ] {
            let state = state_with("disks-devices-fail", mock);
            let Json(v) = devices(State(state), auth()).await;
            assert_eq!(v["items"].as_array().unwrap().len(), 0);
            assert!(
                v["note"].as_str().unwrap_or_default().contains("lsblk"),
                "note 应说明 lsblk 不可用：{v}"
            );
        }
    }

    #[tokio::test]
    async fn devices_route_requires_login_and_returns_200_with_note() {
        let app = crate::build_router(state("disks-devices-route"));
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/disks/devices")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let cookie = login_cookie(&app).await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/disks/devices")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["items"], json!([]));
        assert!(body["note"].as_str().unwrap_or_default().contains("lsblk"));
    }

    // ---------- SMART 健康 ----------

    const HEALTH_LSBLK_ATA: &str = r#"{
      "blockdevices": [
        {"name": "sda", "path": "/dev/null", "type": "disk",
         "model": "Samsung SSD 870", "serial": "S123", "size": "500G", "tran": "sata"}
      ]
    }"#;

    const HEALTH_LSBLK_NVME: &str = r#"{
      "blockdevices": [
        {"name": "nvme0n1", "path": "/dev/null", "type": "disk",
         "model": "WD Black", "serial": "N1", "size": "1T", "tran": "nvme"}
      ]
    }"#;

    const HEALTH_LSBLK_TWO: &str = r#"{
      "blockdevices": [
        {"name": "sda", "path": "/dev/null", "type": "disk",
         "model": "Samsung SSD 870", "serial": "S123", "size": "500G", "tran": "sata"},
        {"name": "sdb", "path": "/dev/null", "type": "disk",
         "model": "Samsung SSD 870", "serial": "S124", "size": "500G", "tran": "sata"}
      ]
    }"#;

    const SMARTCTL_ATA: &str = r#"{
      "smart_status": {"passed": true},
      "model_name": "Samsung SSD 870 EVO 500GB",
      "serial_number": "S123456",
      "temperature": {"current": 35},
      "power_on_time": {"hours": 1234},
      "ata_smart_attributes": {"table": [
        {"id": 5, "raw": {"value": 0, "string": "0"}},
        {"id": 197, "raw": {"value": 2}},
        {"id": 198, "raw": {"value": "1"}}
      ]}
    }"#;

    const SMARTCTL_NVME: &str = r#"{
      "smart_status": {"passed": true},
      "model_name": "WD_BLACK SN850",
      "serial_number": "NVME123",
      "temperature": {"current": 40},
      "power_on_time": {"hours": 500},
      "nvme_smart_health_information_log": {
        "percentage_used": 3,
        "media_errors": 0,
        "temperature": 313,
        "power_on_hours": 500
      }
    }"#;

    /// 仅 NVMe 日志里有温度（Kelvin），没有 `temperature.current`。
    const SMARTCTL_NVME_KELVIN: &str = r#"{
      "smart_status": {"passed": true},
      "model_name": "WD_BLACK SN850",
      "serial_number": "NVME123",
      "nvme_smart_health_information_log": {
        "percentage_used": 3,
        "media_errors": 0,
        "temperature": 313
      }
    }"#;

    #[tokio::test]
    async fn health_ata_device_normalizes_fields() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_ATA))
                .stub_args(
                    "smartctl",
                    &["-aj", "/dev/null"],
                    CmdOutput::ok(SMARTCTL_ATA),
                ),
        );
        let state = state_with("disks-health-ata", mock.clone());
        let Json(v) = health(State(state), auth()).await;

        assert_eq!(v["available"], true);
        assert_eq!(v["checked"].as_u64(), Some(1));
        assert_eq!(v["truncated"], false);
        assert_eq!(v["note"], "");

        let dev = &v["devices"][0];
        assert_eq!(dev["name"], "sda");
        assert_eq!(dev["path"], "/dev/null");
        assert_eq!(dev["model"], "Samsung SSD 870 EVO 500GB");
        assert_eq!(dev["serial"], "S123456");
        assert_eq!(dev["size"], "500G");
        assert_eq!(dev["tran"], "sata");
        assert_eq!(dev["health"], "passed");
        assert_eq!(dev["temperature_c"], 35);
        assert_eq!(dev["power_on_hours"], 1234);
        assert_eq!(dev["reallocated_sectors"], 0);
        assert_eq!(dev["pending_sectors"], 2);
        assert_eq!(dev["uncorrectable_sectors"], 1);
        assert!(dev["percentage_used"].is_null());
        assert!(dev["media_errors"].is_null());
        assert_eq!(dev["note"], "");

        // 固定 argv、5 秒超时、无 shell。
        let specs = mock.specs();
        assert_eq!(specs.len(), 2, "只应调用 lsblk 与一次 smartctl");
        assert_eq!(specs[0].program, "lsblk");
        assert_eq!(
            specs[0].args,
            vec!["-J", "-d", "-o", "NAME,PATH,TYPE,MODEL,SERIAL,SIZE,TRAN"]
        );
        assert_eq!(specs[0].timeout, Duration::from_secs(5));
        assert_eq!(specs[1].program, "smartctl");
        assert_eq!(specs[1].args, vec!["-aj", "/dev/null"]);
        assert_eq!(specs[1].timeout, Duration::from_secs(5));
        assert!(
            specs
                .iter()
                .all(|s| s.program != "sh" && !s.args.iter().any(|a| a.contains(';'))),
            "不得经过 shell：{specs:?}"
        );
    }

    #[tokio::test]
    async fn health_nvme_device_normalizes_fields() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_NVME))
                .stub_args(
                    "smartctl",
                    &["-aj", "/dev/null"],
                    CmdOutput::ok(SMARTCTL_NVME),
                ),
        );
        let state = state_with("disks-health-nvme", mock);
        let Json(v) = health(State(state), auth()).await;

        assert_eq!(v["available"], true);
        assert_eq!(v["checked"].as_u64(), Some(1));
        let dev = &v["devices"][0];
        assert_eq!(dev["name"], "nvme0n1");
        assert_eq!(dev["tran"], "nvme");
        assert_eq!(dev["health"], "passed");
        assert_eq!(dev["temperature_c"], 40);
        assert_eq!(dev["power_on_hours"], 500);
        assert_eq!(dev["percentage_used"], 3);
        assert_eq!(dev["media_errors"], 0);
        assert_eq!(dev["note"], "");
    }

    #[tokio::test]
    async fn health_nvme_kelvin_fallback_converts_to_celsius() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_NVME))
                .stub_args(
                    "smartctl",
                    &["-aj", "/dev/null"],
                    CmdOutput::ok(SMARTCTL_NVME_KELVIN),
                ),
        );
        let state = state_with("disks-health-nvme-kelvin", mock);
        let Json(v) = health(State(state), auth()).await;

        let dev = &v["devices"][0];
        assert_eq!(dev["health"], "passed");
        assert_eq!(
            dev["temperature_c"], 40,
            "313 K 应显示为 40 °C，而不是 313：{dev}"
        );
        assert_eq!(dev["percentage_used"], 3);
        assert_eq!(dev["media_errors"], 0);
    }

    #[tokio::test]
    async fn health_lsblk_keeps_only_physical_disks() {
        const FIXTURE: &str = r#"{
          "blockdevices": [
            {"name": "sda", "path": "/dev/null", "type": "disk",
             "model": "Disk", "serial": "S", "size": "1T", "tran": "sata"},
            {"name": "sda1", "path": "/dev/null", "type": "part",
             "model": null, "serial": null, "size": "1T", "tran": null},
            {"name": "loop0", "path": "/dev/loop0", "type": "loop",
             "model": null, "serial": null, "size": "64M", "tran": null},
            {"name": "loop1", "path": "/dev/loop1", "type": "disk",
             "model": null, "serial": null, "size": "64M", "tran": null},
            {"name": "sr0", "path": "/dev/sr0", "type": "rom",
             "model": null, "serial": null, "size": "1G", "tran": null},
            {"name": "zram0", "path": "/dev/zram0", "type": "disk",
             "model": null, "serial": null, "size": "2G", "tran": null},
            {"name": "bad", "path": "/dev/../etc/passwd", "type": "disk",
             "model": null, "serial": null, "size": "1G", "tran": null},
            {"name": "empty", "path": "", "type": "disk",
             "model": null, "serial": null, "size": "1G", "tran": null},
            {"name": "outside", "path": "/tmp/sda", "type": "disk",
             "model": null, "serial": null, "size": "1G", "tran": null}
          ]
        }"#;
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(FIXTURE))
                .stub_ok("smartctl", SMARTCTL_ATA),
        );
        let state = state_with("disks-health-filter", mock.clone());
        let Json(v) = health(State(state), auth()).await;

        let names: Vec<&str> = v["devices"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["name"].as_str())
            .collect();
        assert_eq!(names, vec!["sda"], "只应保留 /dev 下的物理整盘：{v}");
        assert_eq!(v["checked"].as_u64(), Some(1));
        let calls = mock.calls();
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("smartctl ")).count(),
            1
        );
    }

    #[tokio::test]
    async fn health_without_smartctl_is_unavailable_but_keeps_devices() {
        let mock = Arc::new(MockRunner::new().stub_args(
            "lsblk",
            &["-J"],
            CmdOutput::ok(HEALTH_LSBLK_TWO),
        ));
        let state = state_with("disks-health-missing", mock.clone());
        let Json(v) = health(State(state), auth()).await;

        assert_eq!(v["available"], false);
        assert_eq!(v["checked"].as_u64(), Some(2));
        let devices = v["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 2, "缺 smartctl 也要显示设备");
        for dev in devices {
            assert_eq!(dev["health"], "unknown");
            assert_eq!(dev["model"], "Samsung SSD 870");
            assert!(dev["note"].as_str().unwrap().contains("smartmontools"));
        }

        let note = v["note"].as_str().unwrap();
        assert!(note.contains("未安装 smartmontools"), "{note}");
        assert!(note.contains("apt install smartmontools"), "{note}");
        assert!(note.contains("刷新"), "{note}");

        let calls = mock.calls();
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("smartctl ")).count(),
            1,
            "首个 Unavailable 之后不该继续 spawn：{calls:?}"
        );
        assert!(
            calls
                .iter()
                .all(|c| !c.starts_with("sh ") && !c.contains(';')),
            "运行器不得调用 shell：{calls:?}"
        );
    }

    #[tokio::test]
    async fn health_nonzero_smartctl_with_valid_json_keeps_fields() {
        let out = CmdOutput {
            code: 1,
            stdout: SMARTCTL_ATA.to_string(),
            stderr: "smartctl: /host/secret/path denied".to_string(),
        };
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_ATA))
                .stub_args("smartctl", &["-aj", "/dev/null"], out),
        );
        let state = state_with("disks-health-nonzero", mock);
        let Json(v) = health(State(state), auth()).await;

        let dev = &v["devices"][0];
        assert_eq!(dev["health"], "passed");
        assert_eq!(dev["temperature_c"], 35);
        assert_eq!(dev["reallocated_sectors"], 0);
        assert!(dev["note"].as_str().unwrap().contains("非零"));
        let body = v.to_string();
        assert!(
            !body.contains("/host/secret/path"),
            "响应泄露了 stderr：{body}"
        );
        assert!(!body.contains("denied"), "响应泄露了 stderr：{body}");
    }

    #[tokio::test]
    async fn health_unparsable_smartctl_output_is_unknown_with_note() {
        for (i, (stdout, note_part)) in [("not json", "无法解析"), ("{}", "SMART 健康状态")]
            .into_iter()
            .enumerate()
        {
            let mock = Arc::new(
                MockRunner::new()
                    .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_ATA))
                    .stub_ok("smartctl", stdout),
            );
            let state = state_with(&format!("disks-health-bad-json-{i}"), mock);
            let Json(v) = health(State(state), auth()).await;
            let dev = &v["devices"][0];
            assert_eq!(dev["health"], "unknown", "{stdout}");
            assert!(
                dev["note"].as_str().unwrap().contains(note_part),
                "{stdout} → {dev}"
            );
        }
    }

    /// 第一条 smartctl 返回 Command 错误（模拟超时），第二条正常。
    struct FirstSmartctlFails {
        inner: MockRunner,
        attempts: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl CommandRunner for FirstSmartctlFails {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.inner.run(program, args, timeout).await
        }

        async fn exec(&self, spec: CmdSpec) -> zaobot_tools::error::ToolResult<CmdOutput> {
            if spec.program == "smartctl" {
                let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    return Err(ToolError::Command {
                        program: "smartctl".into(),
                        reason: "超时（5s）".into(),
                    });
                }
            }
            self.inner.exec(spec).await
        }
    }

    #[tokio::test]
    async fn health_command_error_only_marks_that_disk_unknown() {
        let runner = FirstSmartctlFails {
            inner: MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_TWO))
                .stub_ok("smartctl", SMARTCTL_ATA),
            attempts: AtomicUsize::new(0),
        };
        let state = state_with("disks-health-cmd-err", Arc::new(runner));
        let Json(v) = health(State(state), auth()).await;

        assert_eq!(v["available"], true, "工具在，单盘失败不影响 available");
        assert_eq!(v["checked"].as_u64(), Some(2));
        let devices = v["devices"].as_array().unwrap();
        assert_eq!(devices[0]["health"], "unknown");
        assert!(devices[0]["note"].as_str().unwrap().contains("失败或超时"));
        assert_eq!(devices[1]["health"], "passed");
    }

    #[tokio::test]
    async fn health_lsblk_failure_returns_200_with_empty_devices() {
        let cases: Vec<Arc<dyn CommandRunner>> = vec![
            Arc::new(MockRunner::new().stub_ok("lsblk", "not json")),
            Arc::new(MockRunner::new().stub("lsblk", CmdOutput::fail(1, "lsblk: nope"))),
            Arc::new(MockRunner::new()),
        ];
        for (i, mock) in cases.into_iter().enumerate() {
            let app =
                crate::build_router(state_with(&format!("disks-health-lsblk-fail-{i}"), mock));
            let cookie = login_cookie(&app).await;
            let resp = app
                .oneshot(
                    Request::builder()
                        .uri("/api/disks/health")
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["available"], false);
            assert_eq!(body["checked"].as_u64(), Some(0));
            assert_eq!(body["devices"], json!([]));
            assert!(body["note"].as_str().unwrap().contains("lsblk"));
        }
    }

    #[tokio::test]
    async fn health_route_requires_login_rejects_writes_and_unknown_subpaths() {
        let app = crate::build_router(state("disks-health-route"));
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/disks/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let cookie = login_cookie(&app).await;
        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/disks/health")
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} /api/disks/health 不该存在"
            );
        }
        for uri in [
            "/api/disks/health/extra",
            "/api/disks/health/1",
            "/api/disks/healthz",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri} 不该存在");
        }
    }

    #[tokio::test]
    async fn health_truncates_after_eight_disks() {
        let disks: Vec<Value> = (0u8..10)
            .map(|i| {
                json!({
                    "name": format!("sd{}", (b'a' + i) as char),
                    "path": "/dev/null",
                    "type": "disk",
                    "model": "Test Disk",
                    "serial": format!("S{i}"),
                    "size": "1G",
                    "tran": "sata",
                })
            })
            .collect();
        let stdout = json!({ "blockdevices": disks }).to_string();
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("lsblk", &stdout)
                .stub_ok("smartctl", SMARTCTL_ATA),
        );
        let state = state_with("disks-health-truncated", mock.clone());
        let Json(v) = health(State(state), auth()).await;

        assert_eq!(v["truncated"], true);
        assert_eq!(v["checked"].as_u64(), Some(8));
        assert_eq!(v["devices"].as_array().unwrap().len(), 8);
        assert!(v["note"].as_str().unwrap().contains('8'));
        let smartctl_calls = mock
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("smartctl "))
            .count();
        assert_eq!(smartctl_calls, 8, "超过 8 块时只查前 8 块");
    }

    #[tokio::test]
    async fn probe_health_returns_same_shape_as_the_route() {
        let mock: Arc<dyn CommandRunner> = Arc::new(
            MockRunner::new()
                .stub_args("lsblk", &["-J"], CmdOutput::ok(HEALTH_LSBLK_ATA))
                .stub_args(
                    "smartctl",
                    &["-aj", "/dev/null"],
                    CmdOutput::ok(SMARTCTL_ATA),
                ),
        );
        let v = probe_health(&mock).await;
        assert_eq!(v["available"], true);
        assert_eq!(v["checked"].as_u64(), Some(1));
        assert_eq!(v["truncated"], false);
        assert_eq!(v["devices"][0]["health"], "passed");
        assert_eq!(v["devices"][0]["temperature_c"], 35);
    }

    /// 抽取后的探测体不依赖 AppState：缺 smartctl 时仍返回完整未知快照。
    #[tokio::test]
    async fn probe_health_without_smartctl_returns_unknown_snapshot() {
        let mock: Arc<dyn CommandRunner> = Arc::new(MockRunner::new().stub_args(
            "lsblk",
            &["-J"],
            CmdOutput::ok(HEALTH_LSBLK_ATA),
        ));
        let v = probe_health(&mock).await;
        assert_eq!(v["available"], false);
        assert_eq!(v["checked"].as_u64(), Some(1));
        assert_eq!(v["devices"][0]["health"], "unknown");
        assert!(v["note"].as_str().unwrap().contains("smartmontools"));
    }

    // ---------- 列表形状 ----------

    #[tokio::test]
    async fn list_returns_mounts_skipped_and_read_only_fields() {
        let Json(v) = list(State(state("disks-shape")), auth()).await.unwrap();
        let items = v["items"].as_array().expect("items 必须是数组");
        assert_eq!(v["mounts"].as_u64().unwrap(), items.len() as u64);
        assert!(v["skipped_pseudo_fs"].is_u64());

        for item in items {
            for key in [
                "mount",
                "device",
                "fs",
                "total_bytes",
                "used_bytes",
                "available_bytes",
                "used_percent",
                "removable",
                "read_only",
                "options",
                "inodes_total",
                "inodes_used",
                "inodes_free",
                "inodes_percent",
            ] {
                assert!(item.get(key).is_some(), "缺少字段 {key}：{item}");
            }
            assert!(
                item["read_only"].is_boolean() || item["read_only"].is_null(),
                "read_only 只能是 bool 或 null：{item}"
            );
            assert!(item["options"].is_string(), "{item}");
            assert!(item["total_bytes"].as_u64().unwrap() > 0);
        }
    }

    /// `/api/disks` 刻意不接受参数：查询串既不改响应，也不会被拼接给工具。
    #[tokio::test]
    async fn query_parameters_are_ignored() {
        let app = crate::build_router(state("disks-query"));
        let cookie = login_cookie(&app).await;
        let plain = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/disks")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(plain.status(), StatusCode::OK);
        let with_query = app
            .oneshot(
                Request::builder()
                    .uri("/api/disks?sort=usage&filter=read_only&mount=/")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(with_query.status(), StatusCode::OK);
    }

    // ---------- 错误映射 ----------

    #[tokio::test]
    async fn tool_failures_are_generic_502_without_stderr() {
        for err in [
            ToolError::Unavailable("statvfs failed at /secret/path".into()),
            ToolError::Internal("无法读取挂载点：/secret/path".into()),
            ToolError::Command {
                program: "disk_usage".into(),
                reason: "permission denied at /secret/path".into(),
            },
        ] {
            let mapped = DisksError::from_tool(err);
            assert_eq!(mapped.status, StatusCode::BAD_GATEWAY);
            assert!(!mapped.message.contains("/secret/path"));
            assert!(mapped.hint.as_deref().unwrap_or_default().contains("日志"));

            let response = mapped.into_response();
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(body.contains("查询磁盘信息失败"), "{body}");
            assert!(!body.contains("/secret/path"), "响应体泄露了路径：{body}");
            assert!(
                !body.contains("permission denied"),
                "响应体泄露了 stderr：{body}"
            );
        }
    }

    #[test]
    fn tool_bad_args_is_400_and_unknown_is_500() {
        let bad = DisksError::from_tool(ToolError::BadArgs("path 不合法".into()));
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        assert!(bad.message.contains("path"));

        let unknown = DisksError::from_tool(ToolError::Unknown("mount_all".into()));
        assert_eq!(unknown.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!unknown.message.contains("mount_all"));
    }

    #[test]
    fn malformed_tool_output_is_502_not_an_empty_list() {
        for bad in [
            json!({}),
            json!({ "mounts": 0, "skipped_pseudo_fs": 0 }),
            json!({ "mounts": "zero", "skipped_pseudo_fs": 0, "items": [] }),
            json!({ "mounts": 0, "skipped_pseudo_fs": -1, "items": [] }),
            json!([1, 2, 3]),
        ] {
            let err = shape_of(bad.clone()).unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_GATEWAY, "{bad}");
            assert!(!err.message.contains("statvfs"));
        }
    }

    // ---------- 路由边界 ----------

    #[tokio::test]
    async fn disks_route_requires_login() {
        let app = crate::build_router(state("disks-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/disks")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn there_are_no_write_endpoints() {
        let app = crate::build_router(state("disks-405"));
        let cookie = login_cookie(&app).await;

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/disks")
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} /api/disks 不该存在"
            );
        }

        // 没有 mount / umount / format / fsck 一类路径；凭空编造就是 404。
        for uri in [
            "/api/disks/mount",
            "/api/disks/umount",
            "/api/disks/format",
            "/api/disks/fsck",
            "/api/disks/1/mount",
            "/api/disks/1/umount",
        ] {
            for method in ["POST", "PUT", "DELETE", "PATCH"] {
                let resp = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(uri)
                            .header("cookie", &cookie)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::NOT_FOUND,
                    "{method} {uri} 不该存在"
                );
            }
        }
    }

    // ---------- 路由测试辅助：登录拿 session cookie ----------

    /// 直接走真实登录接口，拿到可用于后续请求的 session cookie。
    async fn login_cookie(app: &axum::Router) -> String {
        let body = json!({
            "username": "admin",
            "password": "Admin-12345",
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "测试管理员登录应成功");
        let set_cookie = resp
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .expect("登录响应必须带 Set-Cookie");
        set_cookie
            .split(';')
            .next()
            .expect("cookie 至少有一段")
            .to_string()
    }
}
