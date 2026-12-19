use std::collections::HashMap;

use crate::ToolCtx;
use crate::error::{ToolError, ToolResult};
use crate::spec::DiskUsageArgs;
use crate::tools::pct;
use serde_json::{Value, json};

/// 挂载元数据的唯一来源。只读；不读 `/etc/fstab`，不调用 `mount` / `findmnt`。
const PROC_SELF_MOUNTS: &str = "/proc/self/mounts";

/// `/proc/self/mounts` 里的一行（只保留展示需要的字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct MountMeta {
    read_only: bool,
    options: String,
}

/// 挂载点 → 元数据。同一挂载点出现多次时以后出现的为准：后挂载覆盖先挂载。
#[derive(Debug, Default)]
struct MountTable {
    entries: HashMap<String, MountMeta>,
}

impl MountTable {
    fn load() -> Self {
        Self::load_from(PROC_SELF_MOUNTS)
    }

    /// 非 Linux / 容器里没有 `/proc/self/mounts` 时返回空表，调用方据此把
    /// `read_only` 标成 `null`、`options` 留空，而不是伪造「可写」。
    fn load_from(path: &str) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    /// 每行六个空白分隔字段：device、mount point、fs、options、dump、pass。
    /// 缺字段的行直接跳过；不猜测、不补默认挂载点。
    fn parse(text: &str) -> Self {
        let mut entries = HashMap::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let Some(_device) = fields.next() else {
                continue;
            };
            let Some(mount_raw) = fields.next() else {
                continue;
            };
            let Some(_fs) = fields.next() else {
                continue;
            };
            let Some(options_raw) = fields.next() else {
                continue;
            };
            let mount = unescape_mount_field(mount_raw);
            let raw_options = unescape_mount_field(options_raw);
            let read_only = raw_options.split(',').any(|option| option == "ro");
            let options = redact_mount_options(&raw_options);
            entries.insert(mount, MountMeta { read_only, options });
        }
        Self { entries }
    }

    fn get(&self, mount: &str) -> Option<&MountMeta> {
        if let Some(meta) = self.entries.get(mount) {
            return Some(meta);
        }
        // 极端情况下 sysinfo 的挂载点带尾部斜杠（根除外），去掉再试一次。
        let trimmed = mount.trim_end_matches('/');
        if trimmed.is_empty() {
            None
        } else {
            self.entries.get(trimmed)
        }
    }
}

/// 挂载选项里可能带凭据的键名片段。键名**包含**任一片段（大小写不敏感）
/// 就把值脱敏，而不是只匹配固定键名；这样 `passphrase_passwd`、
/// `password_file`、`credential`、`keytab`、`proxy_password`、`auth` 等
/// 变体也能覆盖。键名与顺序保留。
const SENSITIVE_OPTION_KEY_PARTS: &[&str] = &["pass", "secret", "token", "cred", "key", "auth"];

/// 按键名是否包含敏感词判断。只做 ASCII 大小写折叠，键名本身原样保留。
fn sensitive_option_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    SENSITIVE_OPTION_KEY_PARTS
        .iter()
        .any(|part| lowered.contains(part))
}

/// 按逗号切分挂载选项，把敏感键的值替换为 `<redacted>`。
///
/// `/proc/self/mounts` 的 options 是原样的挂载参数，CIFS / NFS / FUSE 等
/// 可能把口令、凭据文件路径或令牌写进去；面板只做展示，不能把这些值带进
/// API 响应。键名匹配不区分 ASCII 大小写，其它选项与顺序保持原样。
fn redact_mount_options(options: &str) -> String {
    options
        .split(',')
        .map(|option| match option.split_once('=') {
            Some((key, _value)) if sensitive_option_key(key) => {
                format!("{key}=<redacted>")
            }
            _ => option.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// `/proc/self/mounts` 只转义空格、制表符与反斜杠；其它 `\NNN` 原样保留。
fn unescape_mount_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            match bytes.get(index + 1..index + 4) {
                Some(escape) if escape == &b"040"[..] => {
                    out.push(b' ');
                    index += 4;
                    continue;
                }
                Some(escape) if escape == &b"011"[..] => {
                    out.push(b'\t');
                    index += 4;
                    continue;
                }
                Some(escape) if escape == &b"134"[..] => {
                    out.push(b'\\');
                    index += 4;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InodeStats {
    total: u64,
    used: u64,
    free: u64,
}

/// inode 用量。只读 `statvfs`；权限不足、挂载点消失、非 Unix 一律返回
/// `None`，调用方写 null，绝不退回 0。
#[cfg(unix)]
#[allow(clippy::useless_conversion)] // f_files 在 64 位是 u64、32 位是 u32；try_from 两边都安全。
fn inode_stats(mount: &str) -> Option<InodeStats> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(std::ffi::OsStr::new(mount).as_bytes()).ok()?;
    // SAFETY: `statvfs` 只读取路径并填充本栈上的结构体；`path` 是 NUL 结尾的
    // 有效 C 字符串，`stat` 在调用期间独占可变借用。
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let total = u64::try_from(stat.f_files).ok()?;
    let free = u64::try_from(stat.f_ffree).ok()?;
    // 有的文件系统不做 inode 记账（f_files = 0）。这不是「0 个 inode」，
    // 而是没有这个数字，按不可用处理。
    if total == 0 {
        return None;
    }
    Some(InodeStats {
        total,
        used: total.saturating_sub(free),
        free,
    })
}

#[cfg(not(unix))]
fn inode_stats(_mount: &str) -> Option<InodeStats> {
    None
}

/// 给一行补挂载元数据与 inode。缺失时字段存在但为 null / 空串，形状稳定，
/// 前端不需要区分「缺键」。
fn apply_metadata(row: &mut Value, meta: Option<&MountMeta>, inodes: Option<InodeStats>) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    match meta {
        Some(meta) => {
            obj.insert("read_only".into(), json!(meta.read_only));
            obj.insert("options".into(), json!(meta.options.clone()));
        }
        None => {
            obj.insert("read_only".into(), Value::Null);
            obj.insert("options".into(), json!(""));
        }
    }
    match inodes {
        Some(stats) => {
            obj.insert("inodes_total".into(), json!(stats.total));
            obj.insert("inodes_used".into(), json!(stats.used));
            obj.insert("inodes_free".into(), json!(stats.free));
            obj.insert("inodes_percent".into(), json!(pct(stats.used, stats.total)));
        }
        None => {
            for key in [
                "inodes_total",
                "inodes_used",
                "inodes_free",
                "inodes_percent",
            ] {
                obj.insert(key.into(), Value::Null);
            }
        }
    }
}

pub async fn run(_ctx: &ToolCtx, args: DiskUsageArgs) -> ToolResult<Value> {
    let disks = sysinfo::Disks::new_with_refreshed_list()
        .map_err(|e| ToolError::Internal(format!("无法读取挂载点：{e}")))?;

    // 元数据只读一次。拿不到时表为空，每行显式标「未知」。
    let mount_table = MountTable::load();

    // (挂载点, 行)
    let mut rows: Vec<(String, Value)> = Vec::new();
    let mut skipped = 0usize;
    for d in disks.iter() {
        let total = d.total_space();
        if total == 0 {
            // squashfs / snap / proc 之类的伪文件系统，报出来只会干扰判断
            skipped += 1;
            continue;
        }
        let mount = d.mount_point().to_string_lossy().to_string();
        let available = d.available_space();
        let used = total.saturating_sub(available);
        let mut row = json!({
            "mount": mount,
            "device": d.name().to_string_lossy(),
            "fs": d.file_system().to_string_lossy(),
            "total_bytes": total,
            "used_bytes": used,
            "available_bytes": available,
            "used_percent": pct(used, total),
            "removable": d.is_removable(),
        });
        apply_metadata(&mut row, mount_table.get(&mount), inode_stats(&mount));
        rows.push((mount, row));
    }

    let Some(target) = args.path else {
        return Ok(json!({
            "mounts": rows.len(),
            "skipped_pseudo_fs": skipped,
            "items": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        }));
    };

    // 最长前缀匹配：/var/lib/docker 同时匹配 / 和 /var/lib/docker，要选长的那个
    let want = target.as_str();
    let mut best: Option<(usize, Value)> = None;
    for (mount, row) in &rows {
        let hit = mount == want
            || mount == "/"
            || want.starts_with(&format!("{}/", mount.trim_end_matches('/')));
        if !hit {
            continue;
        }
        let len = mount.len();
        let better = match &best {
            None => true,
            Some((cur, _)) => len > *cur,
        };
        if better {
            best = Some((len, row.clone()));
        }
    }

    match best {
        Some((_, row)) => Ok(json!({
            "path": want,
            "match": "longest_mount_prefix",
            "items": [row],
        })),
        None => Err(ToolError::BadArgs(format!(
            "没有挂载点包含 {want}；这台机器的挂载点是 {}",
            rows.iter()
                .map(|(m, _)| m.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AbsPath;

    // ---------- 纯解析：/proc/self/mounts 与转义 ----------

    #[test]
    fn unescape_decodes_only_the_three_mount_escapes() {
        assert_eq!(unescape_mount_field(r"/mnt/a\040b"), "/mnt/a b");
        assert_eq!(unescape_mount_field(r"/mnt/a\011b"), "/mnt/a\tb");
        assert_eq!(unescape_mount_field(r"/mnt/a\134b"), r"/mnt/a\b");
        assert_eq!(unescape_mount_field(r"/mnt/a\043b"), r"/mnt/a\043b");
        assert_eq!(unescape_mount_field("/mnt/中文"), "/mnt/中文");
        // 不完整的转义序列原样保留，不吞字符。
        assert_eq!(unescape_mount_field(r"/mnt/a\04"), r"/mnt/a\04");
        assert_eq!(unescape_mount_field("\\"), "\\");
    }

    #[test]
    fn redacts_sensitive_mount_option_values_only() {
        assert_eq!(
            redact_mount_options("rw,password=secret,credentials=/etc/cifs,token=abc,noatime"),
            "rw,password=<redacted>,credentials=<redacted>,token=<redacted>,noatime"
        );
        assert_eq!(
            redact_mount_options(
                "cred=abc,secret=xyz,key=material,PASSWORD=Secret,Credentials=/etc/x"
            ),
            "cred=<redacted>,secret=<redacted>,key=<redacted>,PASSWORD=<redacted>,Credentials=<redacted>"
        );
        // CIFS 的 pass/passwd、keyfile 与 api_key 也必须覆盖。
        assert_eq!(
            redact_mount_options(
                "rw,pass=secret,passwd=hunter2,keyfile=/etc/key,api_key=abc,noatime"
            ),
            "rw,pass=<redacted>,passwd=<redacted>,keyfile=<redacted>,api_key=<redacted>,noatime"
        );
        assert_eq!(
            redact_mount_options("PASS=secret,Passwd=x,KEYFILE=/etc/key,API_KEY=abc"),
            "PASS=<redacted>,Passwd=<redacted>,KEYFILE=<redacted>,API_KEY=<redacted>"
        );
        // 按「键名包含敏感词」匹配，覆盖常见变体。
        assert_eq!(
            redact_mount_options(
                "passphrase_passwd=secret,password_file=/etc/pw,credential=abc,keytab=/etc/krb5.keytab,proxy_password=x,auth=token,noatime"
            ),
            "passphrase_passwd=<redacted>,password_file=<redacted>,credential=<redacted>,keytab=<redacted>,proxy_password=<redacted>,auth=<redacted>,noatime"
        );
        assert_eq!(
            redact_mount_options("AUTH=abc,Proxy_Password=x,Credential=y,Keytab=/etc/k"),
            "AUTH=<redacted>,Proxy_Password=<redacted>,Credential=<redacted>,Keytab=<redacted>"
        );
        // 普通选项与顺序不受影响；`errors=remount-ro` 不能被当成 `ro`。
        assert_eq!(
            redact_mount_options("rw,noatime,errors=remount-ro"),
            "rw,noatime,errors=remount-ro"
        );
        // 没有值的裸键没有可泄露的内容；空值仍按「有值」处理。
        assert_eq!(redact_mount_options("password"), "password");
        assert_eq!(redact_mount_options("password="), "password=<redacted>");
        assert_eq!(redact_mount_options(""), "");
    }

    #[test]
    fn parse_redacts_options_without_changing_read_only() {
        let text = "\
/dev/sdc1 /mnt/share cifs ro,pass=secret,keyfile=/etc/key,api_key=abc,credentials=/etc/cifs/creds 0 0
/dev/sdd1 /mnt/plain ext4 rw,noatime 0 0
";
        let table = MountTable::parse(text);
        let share = table.get("/mnt/share").expect("挂载点应存在");
        assert!(share.read_only, "ro 判定必须基于原始选项");
        assert_eq!(
            share.options,
            "ro,pass=<redacted>,keyfile=<redacted>,api_key=<redacted>,credentials=<redacted>"
        );
        assert!(!share.options.contains("secret"));
        assert!(!share.options.contains("/etc/key"));
        assert!(!share.options.contains("/etc/cifs/creds"));
        assert_eq!(
            table.get("/mnt/plain").map(|meta| meta.options.as_str()),
            Some("rw,noatime")
        );
    }

    #[test]
    fn parse_proc_mounts_extracts_ro_options_and_unescaped_mount_point() {
        let text = "\
/dev/sda1 / ext4 rw,relatime 0 0
/dev/sdb1 /mnt/data\\040disk xfs ro,nosuid,nodev 0 0
tmpfs /run/user/1000 tmpfs rw,nosuid,nodev,noexec,relatime 0 0
malformed line
";
        let table = MountTable::parse(text);
        assert_eq!(
            table.get("/"),
            Some(&MountMeta {
                read_only: false,
                options: "rw,relatime".into(),
            })
        );
        assert_eq!(
            table.get("/mnt/data disk"),
            Some(&MountMeta {
                read_only: true,
                options: "ro,nosuid,nodev".into(),
            })
        );
        assert_eq!(
            table.get("/run/user/1000").map(|m| m.read_only),
            Some(false)
        );
        assert_eq!(table.entries.len(), 3, "缺字段的行必须跳过");
    }

    #[test]
    fn later_mount_of_same_point_wins() {
        let text = "\
/dev/sda1 /data ext4 rw 0 0
/dev/sdb1 /data ext4 ro 0 0
";
        let table = MountTable::parse(text);
        assert_eq!(
            table.get("/data"),
            Some(&MountMeta {
                read_only: true,
                options: "ro".into(),
            })
        );
    }

    #[test]
    fn missing_proc_mounts_is_an_empty_table_not_a_fake_rw() {
        let table = MountTable::load_from("/definitely-no-such-proc-self-mounts-m22-05");
        assert!(table.entries.is_empty());
        assert!(table.get("/").is_none());

        let mut row = json!({ "mount": "/" });
        apply_metadata(&mut row, None, None);
        assert!(row["read_only"].is_null(), "未知不能写成 false：{row}");
        assert_eq!(row["options"], "");
        for key in [
            "inodes_total",
            "inodes_used",
            "inodes_free",
            "inodes_percent",
        ] {
            assert!(row[key].is_null(), "{key} 未知必须是 null：{row}");
        }
    }

    #[test]
    fn inode_stats_failure_is_none_not_zero() {
        // 目录不存在 / 无权限：statvfs 失败，必须返回 None。
        assert!(inode_stats("/definitely-no-such-mount-point-m22-05").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn inode_stats_reads_real_filesystem_without_faking() {
        // 测试机至少有一个可 statvfs 的挂载点；根目录通常可以。
        let stats = inode_stats("/").expect("根目录应能读取 statvfs");
        assert!(stats.total > 0, "total 不是伪造的 0：{stats:?}");
        assert!(stats.used <= stats.total);
        assert_eq!(stats.used + stats.free, stats.total);
    }

    #[test]
    fn metadata_is_attached_to_existing_row_without_changing_other_fields() {
        let mut row = json!({
            "mount": "/",
            "device": "/dev/sda1",
            "fs": "ext4",
            "total_bytes": 100,
            "used_bytes": 40,
            "available_bytes": 60,
            "used_percent": 40.0,
            "removable": false,
        });
        apply_metadata(
            &mut row,
            Some(&MountMeta {
                read_only: true,
                options: "ro,noatime".into(),
            }),
            Some(InodeStats {
                total: 1000,
                used: 250,
                free: 750,
            }),
        );
        assert_eq!(row["read_only"], true);
        assert_eq!(row["options"], "ro,noatime");
        assert_eq!(row["inodes_total"], 1000);
        assert_eq!(row["inodes_used"], 250);
        assert_eq!(row["inodes_free"], 750);
        assert_eq!(row["inodes_percent"], 25.0);
        // 既有字段保持不变。
        assert_eq!(row["mount"], "/");
        assert_eq!(row["total_bytes"], 100);
        assert_eq!(row["used_percent"], 40.0);
        assert_eq!(row["removable"], false);
    }

    // ---------- 真实采集 ----------

    #[tokio::test]
    async fn lists_all_mounts() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, DiskUsageArgs { path: None }).await.unwrap();
        assert!(v["items"].is_array());
        // 任何真实机器至少有一个可用挂载点；沙箱里允许为空但不该报错
        assert!(v["mounts"].is_number());
        assert!(v["skipped_pseudo_fs"].is_number());
        for item in v["items"].as_array().unwrap() {
            for key in [
                "mount",
                "device",
                "fs",
                "total_bytes",
                "used_bytes",
                "available_bytes",
                "used_percent",
                "removable",
                // M22-05：只增字段。读不到时存在但为 null / 空串。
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
            if let Some(total) = item["inodes_total"].as_u64() {
                let used = item["inodes_used"].as_u64().unwrap();
                let free = item["inodes_free"].as_u64().unwrap();
                assert_eq!(used + free, total, "inode 用量必须自洽：{item}");
                let percent = item["inodes_percent"].as_f64().unwrap();
                assert!((0.0..=100.0).contains(&percent), "{item}");
            } else {
                assert!(item["inodes_total"].is_null(), "{item}");
                assert!(item["inodes_used"].is_null(), "{item}");
                assert!(item["inodes_free"].is_null(), "{item}");
                assert!(item["inodes_percent"].is_null(), "{item}");
            }
        }
    }

    /// `disk_usage` 的输出会回填给 Agent / 模型：真实采集到的每个敏感键值
    /// 都必须是 `<redacted>`，不能把宿主凭据带进工具结果。
    #[tokio::test]
    async fn run_output_redacts_sensitive_option_values() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, DiskUsageArgs { path: None }).await.unwrap();
        for item in v["items"].as_array().unwrap() {
            let Some(options) = item["options"].as_str() else {
                continue;
            };
            for option in options.split(',') {
                let Some((key, value)) = option.split_once('=') else {
                    continue;
                };
                if sensitive_option_key(key) {
                    assert_eq!(value, "<redacted>", "敏感挂载选项未脱敏：{item}");
                }
            }
        }
    }

    #[tokio::test]
    async fn root_path_matches_something() {
        let ctx = ToolCtx::production();
        let v = run(
            &ctx,
            DiskUsageArgs {
                path: Some(AbsPath::new("/").unwrap()),
            },
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "给定 path 应只返回一个挂载点");
        assert!(items[0]["used_percent"].is_number());
        assert_eq!(items[0]["mount"], "/");
    }

    #[tokio::test]
    async fn path_without_own_mount_falls_back_to_root() {
        let ctx = ToolCtx::production();
        // 绝大多数 Linux 上 "/" 是挂载点，任何绝对路径都应该落到它上面。
        // 这不是兜底，是正确的答案：这些文件确实存在根分区里。
        let p = AbsPath::new("/nonexistent-mount-zzz/deep/path").unwrap();
        let v = run(&ctx, DiskUsageArgs { path: Some(p) }).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0]["total_bytes"].as_u64().unwrap() > 0);
    }

    /// 非 Linux（Windows/macOS）没有 `/proc/self/mounts`：挂载选项与只读标记
    /// 必须是未知，而不是默认的「可写」。inode 要么是真实数字，要么是 null。
    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn non_linux_does_not_fake_mount_metadata() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, DiskUsageArgs { path: None }).await.unwrap();
        for item in v["items"].as_array().unwrap() {
            assert!(item["read_only"].is_null(), "{item}");
            assert_eq!(item["options"], "", "{item}");
            assert!(
                item["inodes_total"].is_u64() || item["inodes_total"].is_null(),
                "{item}"
            );
        }
    }
}
