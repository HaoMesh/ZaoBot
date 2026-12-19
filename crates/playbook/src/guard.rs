//! 写入边界。
//!
//! 这是整个面板最底层的安全机制，比确认门还低一层：
//! 确认门管「谁批准」，这里管「**能不能碰**」。
//!
//! 规则五条，顺序不能变：
//!
//! 0. 路径含软链祖先或叶子 → 拒绝（`SymlinkPath`，C2c R-25b-fix）。
//!    `symlink` / `unlink` 操作的是叶子本身（替换/删除那条链接），只查祖先。
//! 1. 路径在 ZaoBot 的白名单里，且解析后的真实落点仍在白名单根里 → 允许
//! 2. 路径在某个组件的配置根下 → 拒绝（那是宿主的地盘）
//! 3. 路径在宿主敏感清单里（cron / systemd / sudoers / authorized_keys…）→ 拒绝
//!    （C2c P0；清单在 `zaobot_files::is_sensitive_host_path`，与文件页共用）
//! 4. 都不在 → 允许（`/tmp`、用户自己的备份目录）
//!
//! 为什么软链检查在最前：白名单只证明「这个词法路径归面板」，不证明路径的
//! 每一段不是别人插进来的软链。`<data_dir>/nginx/sites-available/x.conf ->
//! /etc/nginx/nginx.conf` 词法上完全在白名单里，写穿的是宿主文件。软链解析
//! 只有一份规则，在 `zaobot_files::resolve_for_write` /
//! `symlink_ancestor_or_leaf`，本模块经 `crate::pathsafe` 调用，不复制逻辑。
//!
//! 为什么白名单优先：纳管 nginx 之后，ZaoBot 要往 `/etc/nginx/conf.d/00-zaobot.conf`
//! 写一行 include——这个文件在 `/etc/nginx` 底下，属于禁区。白名单精确地把它
//! 划出来，禁区依然是禁区。
//!
//! 为什么第 4 条是「允许」而不是「拒绝」：运维脚本要往 `/tmp` 打包、往
//! `/var/backups` 写快照。如果只允许写数据目录，剧本基本没法用。
//!
//! 第 3 条放在第 2 条之后：已经纳管的组件根保留原来的「由宿主管理」提示；
//! 敏感清单只接管那些不属于任何组件根、却能直接持久化 root 的路径。

use crate::pathsafe;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Denied {
        path: String,
        root: String,
        reason: DenyReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyReason {
    /// 环境还没探测完，不敢写
    Pending,
    /// 这个路径归宿主管
    HostManaged,
    /// 宿主敏感路径（cron / systemd / sudoers / authorized_keys…）：
    /// 面板剧本不直接写，必须走对应组件的类型化动作。**不是 reauth**。
    SensitiveHost,
    /// 路径含软链祖先/叶子，或白名单路径解析后跑出了白名单根。
    /// 写动作会跟随软链写到别处，所以整条拒绝。**不是 reauth**。
    SymlinkPath,
}

impl Verdict {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    /// 给人看的一句话。要能直接照着做，不能只说「不允许」。
    pub fn message(&self) -> String {
        match self {
            Self::Allowed => String::new(),
            Self::Denied {
                path,
                root,
                reason: DenyReason::Pending,
            } => {
                format!("拒绝写入 {path}：{root}，请稍后重试")
            }
            Self::Denied {
                path,
                root,
                reason: DenyReason::HostManaged,
            } => format!(
                "拒绝写入 {path}：{root} 由宿主管理，面板不接管这个目录。\
                 要接管请先在「环境」页纳管对应组件。"
            ),
            Self::Denied {
                path,
                reason: DenyReason::SensitiveHost,
                ..
            } => format!(
                "拒绝写入 {path}：宿主敏感路径，面板剧本不直接写；请用对应安全动作\
                 （SSH / 防火墙 / WAF / 站点 / 证书等页面或剧本）。"
            ),
            Self::Denied {
                path,
                reason: DenyReason::SymlinkPath,
                ..
            } => format!("拒绝写入 {path}：路径包含软链，面板剧本不直接写；请改用安全动作"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Ownership {
    /// 未探测完成时不为空：此时任何写入都拒绝。
    /// 「不知道环境就敢写」是面板最不该有的行为。
    pending_reason: Option<String>,
    /// ZaoBot 精确拥有（白名单）
    zaobot: Vec<PathBuf>,
    /// 各组件的配置根（禁区）
    host: Vec<PathBuf>,
    /// 已纳管的组件 kind。剧本可以声明 `requires.adopted`，
    /// 没纳管就不让跑——否则会写进一个没人读的目录，静默无效。
    adopted: Vec<String>,
}

impl Ownership {
    /// 不设组件白名单/禁区。只给测试与「明确没有组件守护需求」的调用方用——
    /// 生产路径请用 `pending()` 起步，扫描完成后再 `with_roots()`。
    ///
    /// **宿主敏感路径仍然拒绝**（C2c P0）：`permissive` 只表示「没有组件根」，
    /// 不表示「可以写 `/etc/cron.d`」。这一条与 `with_roots` 共用清单。
    pub fn permissive() -> Self {
        Self::default()
    }

    /// 还没探测完。此时拒绝一切写入。
    pub fn pending() -> Self {
        Self {
            pending_reason: Some("环境探测尚未完成".into()),
            ..Self::default()
        }
    }

    pub fn with_roots(zaobot: Vec<String>, host: Vec<String>) -> Self {
        Self {
            pending_reason: None,
            zaobot: zaobot.iter().map(|s| normalize(s)).collect(),
            host: host.iter().map(|s| normalize(s)).collect(),
            adopted: Vec::new(),
        }
    }

    /// 登记哪些组件已经被纳管。与白名单分开是因为它们是两件事：
    /// 白名单回答「能写哪」，这个回答「这个组件归不归我管」。
    pub fn adopting(mut self, kinds: Vec<String>) -> Self {
        self.adopted = kinds;
        self
    }

    pub fn is_adopted(&self, kind: &str) -> bool {
        self.adopted.iter().any(|k| k == kind)
    }

    pub fn adopted(&self) -> &[String] {
        &self.adopted
    }

    pub fn is_pending(&self) -> bool {
        self.pending_reason.is_some()
    }

    pub fn zaobot_roots(&self) -> &[PathBuf] {
        &self.zaobot
    }

    pub fn host_roots(&self) -> &[PathBuf] {
        &self.host
    }

    /// 一次写入检查。叶子软链一律拒绝（写动作会跟随它写穿）。
    ///
    /// 需要区分「操作叶子本身的动作」时用 [`Ownership::check_with`]：
    /// `symlink` / `unlink` 的叶子就是被替换/删除的那条链接。
    pub fn check(&self, raw: &str) -> Verdict {
        self.check_with("", raw)
    }

    /// 带动作名的写入检查。
    ///
    /// `action` 只用于区分两类**不写穿叶子**的动作：
    /// - `symlink`：先删旧链接再建新链接，叶子是软链本来就是它的幂等状态；
    /// - `unlink`：删除的就是叶子本身（`remove_file` 不跟随软链）。
    ///
    /// 这两个动作仍要拒绝**祖先**软链（那会把删除/建链引到别的目录），
    /// 其余动作（`file_write` / `file_copy` / `include_*` / `mkdir_p` /
    /// `env_write` / `file_restore` / `site_write` / app 目录 / `tar_gz` …）
    /// 祖先和叶子都查。
    pub fn check_with(&self, action: &str, raw: &str) -> Verdict {
        if let Some(reason) = &self.pending_reason {
            return Verdict::Denied {
                path: raw.to_string(),
                root: reason.clone(),
                reason: DenyReason::Pending,
            };
        }

        let p = normalize(raw);

        // 0. 软链祖先/叶子（C2c P0）。必须在白名单之前：白名单只回答
        //    「这个词法路径归面板」，不回答「这条路径的每一段是不是别人
        //    插进来的软链」。规则本体在 zaobot_files，不在这里复制。
        let leaf_is_operated = matches!(action, "symlink" | "unlink");
        let symlinked = if leaf_is_operated {
            pathsafe::symlink_in_ancestors(Path::new(raw))
        } else {
            pathsafe::symlink_ancestor_or_leaf(Path::new(raw))
        };
        if symlinked {
            return Verdict::Denied {
                path: raw.to_string(),
                root: "路径包含软链".to_string(),
                reason: DenyReason::SymlinkPath,
            };
        }

        // 1. 白名单优先。但白名单不是「解析豁免」：真实落点必须仍在某个
        //    白名单根里（P1 修复）。叶子/祖先软链已在上面拒绝；这里再用
        //    `resolve_for_write` 做一次纵深判断，顺带兜住未来解析规则变化。
        //    `symlink` / `unlink` 不写穿叶子：叶子指向哪里与本次操作无关
        //    （替换/删除的是链接本身），祖先已经查过，直接放行。
        if self.zaobot.iter().any(|r| under(&p, r)) {
            if leaf_is_operated {
                return Verdict::Allowed;
            }
            match pathsafe::resolve_for_write(Path::new(raw)) {
                Ok(real) if self.zaobot.iter().any(|r| under(&real, r)) => {
                    // 白名单里可能有一个**敏感文件**（`00-zaobot.conf`）。
                    // 只允许它本身：借「把它建成目录」再往里写
                    // （`00-zaobot.conf/evil`）等于绕过敏感清单。
                    if pathsafe::is_sensitive_host_path(&real) && !self.zaobot.contains(&real) {
                        return Verdict::Denied {
                            path: raw.to_string(),
                            root: "宿主敏感清单".to_string(),
                            reason: DenyReason::SensitiveHost,
                        };
                    }
                    return Verdict::Allowed;
                }
                _ => {
                    return Verdict::Denied {
                        path: raw.to_string(),
                        root: "白名单路径解析后不在白名单根内".to_string(),
                        reason: DenyReason::SymlinkPath,
                    };
                }
            }
        }

        // 2. 禁区
        if let Some(root) = self.host.iter().find(|r| under(&p, r)) {
            return Verdict::Denied {
                path: raw.to_string(),
                root: root.display().to_string(),
                reason: DenyReason::HostManaged,
            };
        }

        // 3. 宿主敏感路径（P0）。这些路径不属于某个组件配置根，但写进去等于
        //    直接提权：/etc/cron.d、/etc/systemd、/etc/sudoers.d、
        //    authorized_keys……清单在 `zaobot_files::is_sensitive_host_path`，
        //    与文件页的 `needs_reauth` 共用一份，不在这里复制。
        //    顺序放在禁区之后：已经纳管的组件根保留原来的「由宿主管理」提示。
        //    这是**写入边界**，不是 reauth——被盗会话不能靠密码框拦住。
        if pathsafe::is_sensitive_host_path(Path::new(raw)) {
            return Verdict::Denied {
                path: raw.to_string(),
                root: "宿主敏感清单".to_string(),
                reason: DenyReason::SensitiveHost,
            };
        }

        // 4. 自由区
        Verdict::Allowed
    }

    /// 一次检查多条，返回第一条被拒的（叶子软链一律拒绝）。
    pub fn check_all<'a>(&self, paths: impl IntoIterator<Item = &'a String>) -> Verdict {
        self.check_all_with("", paths)
    }

    /// 带动作名的一次多路径检查。engine 用它区分 `symlink` / `unlink` 的叶子。
    pub fn check_all_with<'a>(
        &self,
        action: &str,
        paths: impl IntoIterator<Item = &'a String>,
    ) -> Verdict {
        for p in paths {
            let v = self.check_with(action, p);
            if !v.is_allowed() {
                return v;
            }
        }
        Verdict::Allowed
    }
}

/// 某个动作会写哪些路径。
///
/// 只列「写」的：`tar_gz` 的 `src` 是读，`symlink` 的 `target` 是读。
/// 漏掉一个动作只是少一道闸，多列一个动作会误拒正常剧本——所以宁可
/// 在这里显式列举，也不搞「凡是看起来像路径的参数都查」。
///
/// **`file_copy` 只登记 `to`，不登记 `from`。** 这是整套动作里唯一一个
/// 「读任意位置、写白名单」的动作，这个不对称是刻意的：
///
/// - 读禁区不构成损害。宿主的 `/etc/nginx/sites-available/foo.conf` 本来就
///   是 0644 的文本，`crates/discover` 从 M6 起一直在读它。挡住这个读，
///   导入功能就只有「让用户手工把文件内容贴进输入框」这一条路，而那样
///   更容易贴错。真正危险的是**写**，不是读。
/// - 写白名单是硬约束。把 `from` 也丢进 `check_all`，导入剧本就永远跑不了：
///   它的源按定义就在禁区里，那不是「多一道闸」，是把闸焊死了。
///
/// 所以守门问的问题始终是「这个动作会往哪写」，`from` 不在答案里。
pub fn written_paths(action: &str, args: &BTreeMap<String, String>) -> Vec<String> {
    // `site_write` 的写路径由两个参数拼出来（site_root + domain），不是单一
    // 的 path 键。domain 先过一遍「裸文件名」检查：守卫不能替动作做完整校验，
    // 但更不能把一段能穿越目录的字符串交给白名单判断。
    if action == "site_write" {
        let Some(root) = args.get("site_root") else {
            return Vec::new();
        };
        let domain = match args.get("spec") {
            Some(spec) => serde_json::from_str::<zaobot_sites::spec::SiteSpec>(spec)
                .ok()
                .map(|s| s.domain),
            None => args.get("domain").cloned(),
        };
        let Some(domain) = domain else {
            return Vec::new();
        };
        if domain.is_empty()
            || domain.contains('/')
            || domain.contains('\\')
            || domain.contains("..")
            || domain.contains('\0')
        {
            return Vec::new();
        }
        return vec![format!("{root}/sites-available/{domain}.conf")];
    }

    // 应用实例的写入边界：`<data_dir>/apps/<instance>/**`（ADR-025 §1.4）。
    // 路径由三个参数拼出；任何一个不合法就返回空，交给动作自己拒绝——守卫
    // 不能替动作做完整校验，但更不能把一段能穿越目录的字符串交给白名单判断。
    if action == "app_deploy" || action == "app_destroy" {
        let Some(data_dir) = args.get("data_dir").map(String::as_str) else {
            return Vec::new();
        };
        let Some(instance) = args
            .get("instance")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| args.get("app").map(String::as_str).map(str::trim))
        else {
            return Vec::new();
        };
        if !data_dir.starts_with('/')
            || data_dir.contains('\0')
            || instance.is_empty()
            || instance.len() > 63
            || !instance
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            || instance.starts_with('-')
        {
            return Vec::new();
        }
        return vec![format!("{data_dir}/apps/{instance}")];
    }

    // 数据库导出：写路径由 backup_dir + engine + dump_file 拼出。
    // 任何一个参数不合法就返回空，交给动作自己拒绝——守卫不能替动作做完整
    // 校验，但更不能把一段能穿越目录的字符串交给白名单判断。
    // `db_restore` 只读文件，不登记写入路径。
    if action == "db_dump" {
        let Some(base) = args.get("backup_dir").map(String::as_str) else {
            return Vec::new();
        };
        let Some(engine) = args.get("engine").map(String::as_str) else {
            return Vec::new();
        };
        let Some(file) = args.get("dump_file").map(String::as_str) else {
            return Vec::new();
        };
        if !base.starts_with('/')
            || base.contains('\0')
            || !matches!(engine, "mysql" | "postgres")
            || file.is_empty()
            || file == "."
            || file == ".."
            || file.contains('/')
            || file.contains('\\')
            || file.contains('\0')
        {
            return Vec::new();
        }
        return vec![format!("{base}/{engine}/{file}")];
    }

    // 站点备份/恢复：写目标是 `<backup_dir>`（备份包、pre-restore）与
    // `<site_root>`（恢复时整体覆盖配置）。两者都必须过白名单：
    // 恢复走 `zaobot_files` 的安全解压，但那一层只保证「解包不越界」，
    // 不判断「这个目录归不归面板」。漏登记等于让自定义剧本能把
    // `site_root = //etc/nginx` 写成宿主配置根（R-34 审查发现）。
    if action == "site_backup" || action == "site_restore" {
        let mut out: Vec<String> = Vec::new();
        let keys: &[&str] = if action == "site_restore" {
            &["backup_dir", "site_root"]
        } else {
            &["backup_dir"]
        };
        for key in keys {
            let Some(raw) = args.get(*key).map(String::as_str) else {
                // 参数缺失交给动作自己拒绝；守卫不猜路径。
                return Vec::new();
            };
            if raw.contains('\0') {
                return Vec::new();
            }
            let p = normalize(raw);
            if !p.is_absolute() {
                return Vec::new();
            }
            out.push(p.to_string_lossy().into_owned());
        }
        return out;
    }

    // 防火墙变更的待回滚记录（ADR-037）：只有会挂回滚的变更才写
    // `<data_dir>/firewall-pending`。按参数条件化而不是无条件登记——`allow` /
    // `delete` / `disable` 不写记录，无条件登记会让它们在环境扫描未完成时被
    // 守卫一并拒绝，超出必要范围。
    if matches!(
        action,
        "firewall_rule" | "firewall_toggle" | "firewall_revert_confirm" | "firewall_revert_now"
    ) {
        let writes_pending = match action {
            "firewall_rule" => {
                args.get("operation")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("deny"))
                    && args
                        .get("protocol")
                        .is_none_or(|v| v.trim().is_empty() || v.trim().eq_ignore_ascii_case("tcp"))
            }
            "firewall_toggle" => args.get("enable").is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            }),
            _ => true,
        };
        if !writes_pending {
            return Vec::new();
        }
        let Some(data_dir) = args.get("data_dir") else {
            return Vec::new();
        };
        if !data_dir.starts_with('/') || data_dir.contains('\0') {
            return Vec::new();
        }
        return vec![format!("{data_dir}/firewall-pending")];
    }

    let key = match action {
        "mkdir_p" | "file_write" | "env_write" | "unlink" => "path",
        "symlink" => "link",
        // `symlink` 的 target 不在这里：它不写盘，但会被后续写动作穿过，
        // 由 `actions::symlink` 按真实落点过 `is_sensitive_host_path`。
        "tar_gz" => "dest",
        "prune_files" => "dir",
        "file_copy" => "to",
        // 幂等追加 include 行：路径来自 `file`，必须过白名单
        // （回滚也是同一个文件，undo 不改变归属）。
        "include_ensure" | "include_remove" => "file",
        "file_restore" => "path",
        _ => return Vec::new(),
    };
    args.get(key).cloned().into_iter().collect()
}

/// 词法规范化：消掉 `.` 与 `..`，不做 IO。
///
/// 不能用 `canonicalize`：`file_write` 的目标通常还不存在，
/// 而对不存在的路径 canonicalize 直接失败。
pub(crate) fn normalize(raw: &str) -> PathBuf {
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    for c in Path::new(raw).components() {
        match c {
            Component::RootDir | Component::Prefix(_) => stack.clear(),
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(s) => stack.push(s.to_os_string()),
        }
    }
    let mut out = PathBuf::from("/");
    for s in stack {
        out.push(s);
    }
    out
}

/// `path` 是否落在 `root` 里。文件路径（`/a/b.conf`）也能匹配——
/// `starts_with` 对完全相等的路径同样成立。
fn under(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> Ownership {
        Ownership::with_roots(
            vec![
                "/var/lib/zaobot/nginx".into(),
                "/etc/nginx/conf.d/00-zaobot.conf".into(),
            ],
            vec!["/etc/nginx".into(), "/etc/php".into(), "/etc/docker".into()],
        )
    }

    #[test]
    fn adopted_kinds_are_tracked_separately_from_paths() {
        let o = Ownership::with_roots(vec!["/var/lib/zaobot/nginx".into()], vec![])
            .adopting(vec!["nginx".into()]);
        assert!(o.is_adopted("nginx"));
        assert!(!o.is_adopted("docker"));

        let plain = Ownership::with_roots(vec!["/var/lib/zaobot/nginx".into()], vec![]);
        assert!(!plain.is_adopted("nginx"), "有白名单不等于已纳管");
    }

    #[test]
    fn pending_denies_everything() {
        let o = Ownership::pending();
        assert!(o.is_pending());
        assert!(!o.check("/tmp/x").is_allowed(), "没探测完就不该写任何地方");
    }

    #[test]
    fn permissive_allows_the_free_area() {
        let o = Ownership::permissive();
        for p in ["/var/www/html/x.conf", "/tmp/x", "/srv/app/config.yml"] {
            assert!(o.check(p).is_allowed(), "{p}");
        }
    }

    /// `permissive` 只免掉组件根，不是敏感宿主路径的通行证。
    #[cfg(unix)]
    #[test]
    fn permissive_still_denies_sensitive_host_paths() {
        let o = Ownership::permissive();
        assert!(!o.check("/etc/nginx/nginx.conf").is_allowed());
        assert!(!o.check("/etc/cron.d/x").is_allowed());
    }

    #[test]
    fn zaobot_whitelist_beats_host_block() {
        let o = own();
        // 在禁区里面，但在白名单上
        assert!(o.check("/etc/nginx/conf.d/00-zaobot.conf").is_allowed());
        assert!(
            o.check("/var/lib/zaobot/nginx/sites-enabled/a.conf")
                .is_allowed()
        );
        // 同一个目录下的别人的文件
        assert!(!o.check("/etc/nginx/conf.d/legacy.conf").is_allowed());
        assert!(!o.check("/etc/nginx/sites-enabled/blog.conf").is_allowed());
    }

    #[test]
    fn free_area_is_writable() {
        let o = own();
        for p in [
            "/tmp/backup.tar.gz",
            "/var/backups/x.tar.gz",
            "/srv/site/index.html",
        ] {
            assert!(o.check(p).is_allowed(), "{p} 不该被拒");
        }
    }

    #[test]
    fn traversal_cannot_escape_into_host_root() {
        let o = own();
        // /var/lib/zaobot/nginx 有 4 段，要 4 个 .. 才回到根
        let v = o.check("/var/lib/zaobot/nginx/../../../../etc/nginx/nginx.conf");
        assert!(!v.is_allowed(), "规范化后落进禁区，必须拒：{v:?}");

        // 少一级就落在 /var/etc（自由区），不该被误判成禁区——
        // 规范化是按路径段做的，不是字符串前缀匹配
        assert!(
            o.check("/var/lib/zaobot/nginx/../../../etc/nginx/x")
                .is_allowed()
        );
    }

    #[test]
    fn denial_names_the_blocking_root() {
        let o = own();
        match o.check("/etc/php/8.2/fpm/pool.d/www.conf") {
            Verdict::Denied { root, reason, .. } => {
                assert_eq!(root, "/etc/php");
                assert_eq!(reason, DenyReason::HostManaged);
            }
            v => panic!("应当被拒：{v:?}"),
        }
    }

    #[test]
    fn include_ensure_guards_its_file_path() {
        let o = own();
        let mut ok = BTreeMap::new();
        ok.insert(
            "file".to_string(),
            "/etc/nginx/conf.d/00-zaobot.conf".to_string(),
        );
        ok.insert(
            "line".to_string(),
            "include /var/lib/zaobot/waf/http.conf;".to_string(),
        );
        assert_eq!(
            written_paths("include_ensure", &ok),
            vec!["/etc/nginx/conf.d/00-zaobot.conf"]
        );
        assert!(
            o.check_all(&written_paths("include_ensure", &ok))
                .is_allowed()
        );

        // 同一个目录下别人的文件不在白名单里 → 禁区仍然是禁区
        let mut bad = ok.clone();
        bad.insert(
            "file".to_string(),
            "/etc/nginx/conf.d/legacy.conf".to_string(),
        );
        assert!(
            !o.check_all(&written_paths("include_ensure", &bad))
                .is_allowed()
        );
    }

    /// ADR-037：只有会挂回滚的防火墙变更才登记 `<data_dir>/firewall-pending`。
    #[test]
    fn firewall_written_paths_follow_the_trigger_set() {
        let mut deny = BTreeMap::new();
        deny.insert("operation".to_string(), "deny".to_string());
        deny.insert("data_dir".to_string(), "/var/lib/zaobot".to_string());
        assert_eq!(
            written_paths("firewall_rule", &deny),
            vec!["/var/lib/zaobot/firewall-pending"]
        );

        // 协议缺省 / tcp（大小写不敏感）都命中；udp 不命中。
        let mut deny_tcp = deny.clone();
        deny_tcp.insert("protocol".to_string(), "TCP".to_string());
        assert_eq!(
            written_paths("firewall_rule", &deny_tcp),
            vec!["/var/lib/zaobot/firewall-pending"]
        );
        let mut deny_udp = deny.clone();
        deny_udp.insert("protocol".to_string(), "udp".to_string());
        assert!(written_paths("firewall_rule", &deny_udp).is_empty());

        for op in ["allow", "delete"] {
            let mut m = deny.clone();
            m.insert("operation".to_string(), op.to_string());
            assert!(
                written_paths("firewall_rule", &m).is_empty(),
                "{op} 不写记录"
            );
        }

        for on in ["1", "true", "TRUE", "yes", "on"] {
            let mut m = BTreeMap::new();
            m.insert("enable".to_string(), on.to_string());
            m.insert("data_dir".to_string(), "/var/lib/zaobot".to_string());
            assert_eq!(
                written_paths("firewall_toggle", &m),
                vec!["/var/lib/zaobot/firewall-pending"],
                "enable={on}"
            );
        }
        for off in ["0", "false", "no", "off", ""] {
            let mut m = BTreeMap::new();
            m.insert("enable".to_string(), off.to_string());
            m.insert("data_dir".to_string(), "/var/lib/zaobot".to_string());
            assert!(
                written_paths("firewall_toggle", &m).is_empty(),
                "enable={off}"
            );
        }

        for action in ["firewall_revert_confirm", "firewall_revert_now"] {
            let mut m = BTreeMap::new();
            m.insert("data_dir".to_string(), "/var/lib/zaobot".to_string());
            assert_eq!(
                written_paths(action, &m),
                vec!["/var/lib/zaobot/firewall-pending"],
                "{action}"
            );
            assert!(
                written_paths(action, &BTreeMap::new()).is_empty(),
                "{action} 缺 data_dir 交给动作层 fail-closed"
            );
        }

        // 非法 data_dir：非绝对路径 / 含 NUL 都返回空，绝不猜路径。
        for bad in ["relative/path", "/var/lib/zaobot\0evil"] {
            let mut m = deny.clone();
            m.insert("data_dir".to_string(), bad.to_string());
            assert!(
                written_paths("firewall_rule", &m).is_empty(),
                "data_dir={bad:?}"
            );
        }
    }

    #[test]
    fn written_paths_covers_write_actions_only() {
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), "/etc/nginx/x".to_string());
        args.insert("dest".to_string(), "/tmp/x.tar.gz".to_string());
        args.insert("src".to_string(), "/var/www".to_string());

        assert_eq!(written_paths("file_write", &args), vec!["/etc/nginx/x"]);
        assert_eq!(written_paths("mkdir_p", &args), vec!["/etc/nginx/x"]);
        assert_eq!(
            written_paths("env_write", &args),
            vec!["/etc/nginx/x"],
            "env_write 也要过写入边界"
        );
        assert_eq!(written_paths("tar_gz", &args), vec!["/tmp/x.tar.gz"]);
        // 读动作不产生路径
        assert!(written_paths("dir_stat", &args).is_empty());
        assert!(written_paths("service_status", &args).is_empty());
        // 新增的 compose_owned 只读：即使 args 里带 file / path 也不登记。
        let mut owned = BTreeMap::new();
        owned.insert(
            "file".to_string(),
            "/var/lib/zaobot/compose/x/compose.yaml".to_string(),
        );
        owned.insert("path".to_string(), "/var/lib/zaobot/compose/x".to_string());
        assert!(
            written_paths("compose_owned", &owned).is_empty(),
            "compose_owned 不写任何路径"
        );
        // symlink 只看 link，不看 target
        let mut l = BTreeMap::new();
        l.insert("link".to_string(), "/etc/nginx/sites-enabled/a".to_string());
        l.insert("target".to_string(), "/var/lib/zaobot/nginx/a".to_string());
        assert_eq!(
            written_paths("symlink", &l),
            vec!["/etc/nginx/sites-enabled/a"]
        );
    }

    /// `file_copy` 只算 `to`，`from` 不进门。
    ///
    /// 这不是漏了一道闸，是这道闸只该管一个方向：`from` 按定义就在禁区里
    /// （整个功能就是「把宿主 sites-available 里的文件搬过来」）。把 `from`
    /// 也丢进 `check_all`，`site_import` 会 100% 被拒——不是更安全，是不可用。
    /// 读禁区是无害的（`crates/discover` 一直在读），写白名单才是硬约束。
    #[test]
    fn file_copy_guards_only_the_destination() {
        let o = own();
        let mut ok = BTreeMap::new();
        ok.insert(
            "from".to_string(),
            "/etc/nginx/sites-available/foo.conf".to_string(),
        );
        ok.insert("to".to_string(), "/tmp/foo.com.conf".to_string());

        assert_eq!(written_paths("file_copy", &ok), vec!["/tmp/foo.com.conf"]);
        assert!(
            !written_paths("file_copy", &ok)
                .contains(&"/etc/nginx/sites-available/foo.conf".to_string()),
            "源不该出现在写入清单里"
        );
        assert!(o.check_all(&written_paths("file_copy", &ok)).is_allowed());

        // 反过来：目标落进禁区就必须拒。白名单没有「因为源在禁区所以放行」这种豁免
        let mut bad = BTreeMap::new();
        bad.insert("from".to_string(), "/tmp/foo.conf".to_string());
        bad.insert(
            "to".to_string(),
            "/etc/nginx/sites-available/foo.com.conf".to_string(),
        );
        assert!(!o.check_all(&written_paths("file_copy", &bad)).is_allowed());
    }

    /// `site_write` 的路径是拼出来的：守卫必须能算对，也要对坏域名闭口
    /// （返回空 = 动作自己会拒绝；不能返回一条穿越后的路径）。
    #[test]
    fn site_write_registers_the_generated_conf() {
        let o = own();
        let mut flat = BTreeMap::new();
        flat.insert("site_root".to_string(), "/var/lib/zaobot/nginx".to_string());
        flat.insert("domain".to_string(), "a.example.com".to_string());
        assert_eq!(
            written_paths("site_write", &flat),
            vec!["/var/lib/zaobot/nginx/sites-available/a.example.com.conf"]
        );
        assert!(
            o.check_all(&written_paths("site_write", &flat))
                .is_allowed()
        );

        // spec JSON 是 site_apply 的入口，域名以 spec 为准。
        let mut spec_args = BTreeMap::new();
        spec_args.insert("site_root".to_string(), "/var/lib/zaobot/nginx".to_string());
        spec_args.insert(
            "spec".to_string(),
            r#"{"v":1,"kind":"static","domain":"b.example.com","root":"/srv/b"}"#.to_string(),
        );
        assert_eq!(
            written_paths("site_write", &spec_args),
            vec!["/var/lib/zaobot/nginx/sites-available/b.example.com.conf"]
        );

        // 穿越、坏 JSON、缺参数都不该产生任何路径。
        for (key, value) in [
            ("domain", "../../etc/nginx/x"),
            ("domain", "a/b"),
            ("spec", "{oops"),
        ] {
            let mut bad = BTreeMap::new();
            bad.insert("site_root".to_string(), "/var/lib/zaobot/nginx".to_string());
            bad.insert(key.to_string(), value.to_string());
            assert!(
                written_paths("site_write", &bad).is_empty(),
                "{key}={value} 不该产生写入路径"
            );
        }
        assert!(written_paths("site_write", &BTreeMap::new()).is_empty());

        // 落进宿主禁区时守卫照常拒绝。
        let mut host = BTreeMap::new();
        host.insert("site_root".to_string(), "/etc/nginx".to_string());
        host.insert("domain".to_string(), "a.example.com".to_string());
        assert!(
            !o.check_all(&written_paths("site_write", &host))
                .is_allowed()
        );
    }

    /// 站点备份/恢复的写目标：`backup_dir`（归档与 pre-restore）和
    /// `site_root`（恢复时整体覆盖配置）。两者都必须过写入边界，
    /// 否则自定义剧本可以把 `site_root` 指向宿主配置根。
    #[test]
    fn site_backup_and_restore_register_backup_and_site_roots() {
        let o = own();
        let mut args = BTreeMap::new();
        args.insert("site_root".to_string(), "/var/lib/zaobot/nginx".to_string());
        args.insert(
            "backup_dir".to_string(),
            "/var/lib/zaobot/backups/sites".to_string(),
        );

        assert_eq!(
            written_paths("site_backup", &args),
            vec!["/var/lib/zaobot/backups/sites"]
        );
        assert_eq!(
            written_paths("site_restore", &args),
            vec!["/var/lib/zaobot/backups/sites", "/var/lib/zaobot/nginx"]
        );
        assert!(
            o.check_all(&written_paths("site_restore", &args))
                .is_allowed()
        );

        // 词法绕行（`//etc`、`/./etc`）归一化后仍落在宿主禁区，必须拒绝。
        for root in ["/etc/nginx", "//etc/nginx", "/./etc/nginx"] {
            let mut host = args.clone();
            host.insert("site_root".to_string(), root.to_string());
            assert!(
                !o.check_all(&written_paths("site_restore", &host))
                    .is_allowed(),
                "{root} 必须被写入边界拒绝"
            );
        }

        // 缺参数时不猜路径；交给动作自己拒绝。
        assert!(written_paths("site_restore", &BTreeMap::new()).is_empty());
    }

    /// 应用动作的写入路径 = `<data_dir>/apps/<instance>`。data_dir 与 instance
    /// 都来自参数，守卫必须能算对，也要对穿越/非法实例名闭口。
    #[test]
    fn app_actions_register_the_instance_directory() {
        let o = own();
        let mut args = BTreeMap::new();
        args.insert("app".to_string(), "redis".to_string());
        args.insert("data_dir".to_string(), "/var/lib/zaobot".to_string());
        args.insert("instance".to_string(), "redis-2".to_string());
        for action in ["app_deploy", "app_destroy"] {
            assert_eq!(
                written_paths(action, &args),
                vec!["/var/lib/zaobot/apps/redis-2"]
            );
            assert!(o.check_all(&written_paths(action, &args)).is_allowed());
        }

        // 没有 instance 时退回 app id（与动作的默认一致）。
        let mut default_instance = args.clone();
        default_instance.remove("instance");
        assert_eq!(
            written_paths("app_deploy", &default_instance),
            vec!["/var/lib/zaobot/apps/redis"]
        );

        // 非法实例名、相对 data_dir、缺 data_dir 都不产生路径。
        for (key, value) in [
            ("instance", "../etc"),
            ("instance", "a/b"),
            ("instance", "Redis"),
            ("instance", "-x"),
            ("data_dir", "var/lib/zaobot"),
        ] {
            let mut bad = args.clone();
            bad.insert(key.to_string(), value.to_string());
            assert!(
                written_paths("app_deploy", &bad).is_empty(),
                "{key}={value} 不该产生写入路径"
            );
        }
        assert!(written_paths("app_deploy", &BTreeMap::new()).is_empty());

        // data_dir 落进宿主禁区时守卫照常拒绝。
        let mut host = args.clone();
        host.insert("data_dir".to_string(), "/etc/nginx".to_string());
        assert!(
            !o.check_all(&written_paths("app_deploy", &host))
                .is_allowed()
        );
    }

    // ---------------- C2c P0：宿主敏感路径写拒绝 ----------------

    /// `/etc/cron.d`、`/etc/systemd` 这类路径不在任何组件配置根里，却能让
    /// 通用 `file_write` 直接提权。必须是 `SensitiveHost` 拒绝，不是 reauth。
    #[cfg(unix)]
    #[test]
    fn sensitive_host_targets_are_denied_without_reauth() {
        let o = own();
        for path in [
            "/etc/cron.d/zaobot",
            "/etc/systemd/system/zaobot.service",
            "/etc/sudoers.d/90-zaobot",
            "/root/.ssh/authorized_keys",
            "/home/alice/.ssh/authorized_keys",
            "/etc/pam.d/sshd",
            "/etc/ld.so.preload",
            "/etc/profile.d/zaobot.sh",
        ] {
            match o.check(path) {
                Verdict::Denied {
                    reason: DenyReason::SensitiveHost,
                    ..
                } => {}
                other => panic!("{path} 应当按 SensitiveHost 拒绝：{other:?}"),
            }
            let msg = o.check(path).message();
            assert!(
                msg.contains("宿主敏感路径，面板剧本不直接写；请用对应安全动作"),
                "{msg}"
            );
            assert!(!msg.contains("再认证") && !msg.contains("密码"), "{msg}");
        }

        // 面板白名单优先：zaobot site root 写仍然允许。
        let mut site = BTreeMap::new();
        site.insert("site_root".to_string(), "/var/lib/zaobot/nginx".to_string());
        site.insert("domain".to_string(), "a.example.com".to_string());
        assert!(
            o.check_all(&written_paths("site_write", &site))
                .is_allowed()
        );

        // 自由区不误伤：/var/www、/srv、compose 根都允许。
        for path in [
            "/var/www/html/index.html",
            "/srv/app/data.txt",
            "/var/lib/zaobot/compose/myapp/compose.yaml",
            "/tmp/backup.tar.gz",
        ] {
            assert!(o.check(path).is_allowed(), "{path} 不该被拒");
        }

        // 组件配置根保留原来的「由宿主管理」文案，不被 SensitiveHost 抢走。
        match o.check("/etc/nginx/conf.d/legacy.conf") {
            Verdict::Denied {
                reason: DenyReason::HostManaged,
                root,
                ..
            } => assert_eq!(root, "/etc/nginx"),
            other => panic!("{other:?}"),
        }
        assert!(o.check("/etc/nginx/conf.d/00-zaobot.conf").is_allowed());
    }

    /// 敏感清单是写入边界，与 ownership 的配置根无关：连 `permissive`
    /// （只有测试会用）也不能写敏感宿主路径，而普通自由区照常放行。
    #[cfg(unix)]
    #[test]
    fn sensitive_host_is_independent_of_ownership_lists() {
        let o = Ownership::permissive();
        assert!(o.check("/tmp/anything").is_allowed());
        assert!(o.check("/etc/cron.d/x").message().contains("宿主敏感路径"));
        assert!(!o.check("/etc/systemd/system/x.service").is_allowed());
    }

    /// 白名单里可能是单个敏感文件（`00-zaobot.conf`）：只允许它本身，
    /// 不能把它建成目录再往里写（那等于绕过敏感清单）。
    #[cfg(unix)]
    #[test]
    fn a_whitelisted_file_cannot_masquerade_as_a_directory() {
        // 不设组件根：这条只考「白名单文件 vs 敏感清单」。
        let o = Ownership::with_roots(vec!["/etc/nginx/conf.d/00-zaobot.conf".into()], Vec::new());
        assert!(
            o.check("/etc/nginx/conf.d/00-zaobot.conf").is_allowed(),
            "白名单精确文件仍允许：{:?}",
            o.check("/etc/nginx/conf.d/00-zaobot.conf")
        );
        let v = o.check("/etc/nginx/conf.d/00-zaobot.conf/evil.conf");
        assert!(
            matches!(
                v,
                Verdict::Denied {
                    reason: DenyReason::SensitiveHost | DenyReason::SymlinkPath,
                    ..
                }
            ),
            "白名单文件的子树不能被当成可写目录：{v:?}"
        );
    }

    /// 所有登记写入路径的通用动作都吃到同一条软链检查（不是只修 file_write）。
    #[cfg(unix)]
    #[test]
    fn every_generic_write_action_hits_the_symlink_guard() {
        let base = link_tmp("all-actions");
        let fake = base.join("fake_etc");
        std::fs::create_dir_all(fake.join("cron.d")).unwrap();
        std::os::unix::fs::symlink(&fake, base.join("x")).unwrap();
        let target = format!("{}/x/cron.d/zaobot", base.display());
        let o = Ownership::with_roots(vec![base.join("zaobot").display().to_string()], vec![]);

        for (action, key) in [
            ("file_write", "path"),
            // written_paths 只看键；文件名约束由动作自己拒绝。
            ("env_write", "path"),
            ("mkdir_p", "path"),
            ("include_ensure", "file"),
            ("include_remove", "file"),
            ("file_copy", "to"),
            ("file_restore", "path"),
            ("tar_gz", "dest"),
            ("prune_files", "dir"),
            ("symlink", "link"),
            ("unlink", "path"),
        ] {
            let mut args = BTreeMap::new();
            args.insert(key.to_string(), target.clone());
            let paths = written_paths(action, &args);
            assert!(!paths.is_empty(), "{action} 没登记写入路径");
            let v = o.check_all_with(action, paths.iter());
            assert!(
                matches!(
                    v,
                    Verdict::Denied {
                        reason: DenyReason::SymlinkPath,
                        ..
                    }
                ),
                "{action}: {v:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    // ---------------- R-25b-fix：软链祖先/叶子 ----------------

    #[cfg(unix)]
    fn link_tmp(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "zaobot-guard-link-{}-{tag}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // 构建机的 temp 根自身可能是软链；用 canonical 根，避免测试路径的
        // 祖先里混进一条不是本测试造的链接。
        std::fs::canonicalize(&base).unwrap()
    }

    /// P0-1：父目录软链 + 白名单内的叶子软链都必须拒绝；指向真实 `/etc`
    /// 的路径只做判定、不执行任何动作（不写真实 `/etc`）。
    #[cfg(unix)]
    #[test]
    fn symlink_parent_and_leaf_are_denied_inside_and_outside_the_whitelist() {
        let base = link_tmp("parent-leaf");
        let site = base.join("site");
        std::fs::create_dir_all(site.join("sites-available")).unwrap();
        std::fs::create_dir_all(site.join("sites-enabled")).unwrap();
        let fake_etc = base.join("fake_etc");
        std::fs::create_dir_all(fake_etc.join("cron.d")).unwrap();
        std::fs::write(fake_etc.join("nginx.conf"), "server {}\n").unwrap();

        let o = Ownership::with_roots(vec![site.display().to_string()], vec![]);

        // 1. 父目录软链（`/tmp/x -> fake_etc`），叶子的后半段尚不存在。
        std::os::unix::fs::symlink(&fake_etc, base.join("x")).unwrap();
        let via_parent = format!("{}/x/cron.d/zaobot", base.display());
        let v = o.check(&via_parent);
        assert!(
            matches!(
                v,
                Verdict::Denied {
                    reason: DenyReason::SymlinkPath,
                    ..
                }
            ),
            "父软链必须拒绝：{v:?}"
        );
        assert_eq!(
            v.message(),
            format!("拒绝写入 {via_parent}：路径包含软链，面板剧本不直接写；请改用安全动作")
        );
        assert!(!v.message().contains("再认证"), "{}", v.message());
        assert!(
            !fake_etc.join("cron.d").join("zaobot").exists(),
            "守卫本身不落盘"
        );

        // 2. 白名单内的叶子软链（P1-1）：词法上完全在白名单里也拒绝。
        let leaf = site.join("sites-available").join("x.conf");
        std::os::unix::fs::symlink(fake_etc.join("nginx.conf"), &leaf).unwrap();
        let v = o.check(&leaf.display().to_string());
        assert!(
            matches!(
                v,
                Verdict::Denied {
                    reason: DenyReason::SymlinkPath,
                    ..
                }
            ),
            "{v:?}"
        );
        assert!(
            leaf.symlink_metadata().unwrap().file_type().is_symlink(),
            "守卫不能改链接本身"
        );

        // 3. 悬空叶子软链同样拒绝（`file_restore` 写穿那条）。
        let dangling = site.join("sites-available").join("dangling.conf");
        std::os::unix::fs::symlink(fake_etc.join("cron.d").join("zaobot"), &dangling).unwrap();
        assert!(!o.check(&dangling.display().to_string()).is_allowed());

        // 4. 指向真实 /etc 的软链：只判定、不执行动作，不写真实 /etc。
        let etc_link = base.join("real_etc");
        std::os::unix::fs::symlink("/etc", &etc_link).unwrap();
        let etc_path = format!("{}/real_etc/cron.d/zaobot-r25b-guard", base.display());
        let v = o.check(&etc_path);
        assert!(
            matches!(
                v,
                Verdict::Denied {
                    reason: DenyReason::SymlinkPath,
                    ..
                }
            ),
            "经 /etc 软链的路径必须拒绝：{v:?}"
        );

        // 5. 白名单根本身是软链：同样拒绝（解析后的落点仍在白名单外）。
        let site_alias = base.join("site_alias");
        std::os::unix::fs::symlink(&site, &site_alias).unwrap();
        let alias_o = Ownership::with_roots(vec![site_alias.display().to_string()], vec![]);
        let alias_path = site_alias.join("sites-available").join("new.conf");
        assert!(
            !alias_o
                .check(&alias_path.display().to_string())
                .is_allowed(),
            "白名单根是软链时不能放行"
        );

        // 6. 正常白名单/自由区仍放行（不误伤）。
        for ok in [
            site.join("sites-available").join("new.conf"),
            site.join("sites-enabled").join("new.conf"),
            base.join("free").join("plain.txt"),
            PathBuf::from("/tmp/zaobot-r25b-guard-free"),
        ] {
            let s = ok.display().to_string();
            assert!(o.check(&s).is_allowed(), "{s} 不该被拒：{:?}", o.check(&s));
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// `symlink` / `unlink` 的叶子就是操作对象本身（替换/删除那条链接），
    /// 叶子是软链是正常状态；但祖先软链、写穿动作的叶子仍然拒绝。
    #[cfg(unix)]
    #[test]
    fn link_operations_may_replace_or_remove_the_leaf_but_not_write_through_it() {
        let base = link_tmp("leaf-op");
        let site = base.join("site");
        std::fs::create_dir_all(site.join("sites-available")).unwrap();
        std::fs::create_dir_all(site.join("sites-enabled")).unwrap();
        let conf = site.join("sites-available").join("a.conf");
        std::fs::write(&conf, "server {}\n").unwrap();
        let link = site.join("sites-enabled").join("a.conf");
        std::os::unix::fs::symlink(&conf, &link).unwrap();

        let o = Ownership::with_roots(vec![site.display().to_string()], vec![]);
        let s = link.display().to_string();

        // 写穿动作：叶子软链必须拒（file_write 的备份 copy 会跟随）。
        assert!(!o.check(&s).is_allowed(), "{:?}", o.check(&s));
        // 替换/删除链接本身：允许（否则 site_apply 重跑、site_disable 全挂）。
        assert!(o.check_with("symlink", &s).is_allowed());
        assert!(o.check_with("unlink", &s).is_allowed());

        // 祖先软链仍然拒绝：会在别的目录建链/删文件。
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&site, &alias).unwrap();
        let via_alias = alias
            .join("sites-enabled")
            .join("b.conf")
            .display()
            .to_string();
        for action in ["symlink", "unlink", "file_write"] {
            let v = o.check_with(action, &via_alias);
            assert!(
                matches!(
                    v,
                    Verdict::Denied {
                        reason: DenyReason::SymlinkPath,
                        ..
                    }
                ),
                "{action}: {v:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
