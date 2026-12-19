//! 内置剧本。编进二进制，不依赖磁盘上的任何文件。
//!
//! 为什么内置而不是「首次启动写到磁盘」：写到磁盘就有两个真相来源，
//! 用户改了 YAML 之后升级会覆盖掉、或者不覆盖导致行为与文档不符。
//! 内置的永远只读，用户要改就复制一份成自定义剧本（id 不同）。

use crate::{Playbook, PlaybookError, Result};

/// (id, YAML 源)。加剧本就在这里加一行 + 一个 YAML 文件。
pub const SOURCES: &[(&str, &str)] = &[
    ("backup_dir", include_str!("../playbooks/backup_dir.yaml")),
    (
        "service_restart",
        include_str!("../playbooks/service_restart.yaml"),
    ),
    (
        "service_start",
        include_str!("../playbooks/service_start.yaml"),
    ),
    (
        "service_stop",
        include_str!("../playbooks/service_stop.yaml"),
    ),
    (
        "service_reload",
        include_str!("../playbooks/service_reload.yaml"),
    ),
    (
        "service_enable",
        include_str!("../playbooks/service_enable.yaml"),
    ),
    (
        "service_disable",
        include_str!("../playbooks/service_disable.yaml"),
    ),
    (
        "process_terminate",
        include_str!("../playbooks/process_terminate.yaml"),
    ),
    (
        "process_kill",
        include_str!("../playbooks/process_kill.yaml"),
    ),
    (
        "process_renice",
        include_str!("../playbooks/process_renice.yaml"),
    ),
    ("cert_renew", include_str!("../playbooks/cert_renew.yaml")),
    (
        "cert_renew_auto",
        include_str!("../playbooks/cert_renew_auto.yaml"),
    ),
    ("cert_issue", include_str!("../playbooks/cert_issue.yaml")),
    ("site_create", include_str!("../playbooks/site_create.yaml")),
    ("site_apply", include_str!("../playbooks/site_apply.yaml")),
    ("site_delete", include_str!("../playbooks/site_delete.yaml")),
    (
        "site_delete_disabled",
        include_str!("../playbooks/site_delete_disabled.yaml"),
    ),
    ("site_import", include_str!("../playbooks/site_import.yaml")),
    ("site_enable", include_str!("../playbooks/site_enable.yaml")),
    (
        "site_disable",
        include_str!("../playbooks/site_disable.yaml"),
    ),
    ("nginx_test", include_str!("../playbooks/nginx_test.yaml")),
    (
        "docker_restart",
        include_str!("../playbooks/docker_restart.yaml"),
    ),
    (
        "firewall_allow",
        include_str!("../playbooks/firewall_allow.yaml"),
    ),
    (
        "firewall_deny",
        include_str!("../playbooks/firewall_deny.yaml"),
    ),
    (
        "firewall_delete",
        include_str!("../playbooks/firewall_delete.yaml"),
    ),
    (
        "firewall_enable",
        include_str!("../playbooks/firewall_enable.yaml"),
    ),
    (
        "firewall_disable",
        include_str!("../playbooks/firewall_disable.yaml"),
    ),
    (
        "firewall_revert_confirm",
        include_str!("../playbooks/firewall_revert_confirm.yaml"),
    ),
    (
        "firewall_revert_now",
        include_str!("../playbooks/firewall_revert_now.yaml"),
    ),
    ("ssh_harden", include_str!("../playbooks/ssh_harden.yaml")),
    (
        "ssh_port_set",
        include_str!("../playbooks/ssh_port_set.yaml"),
    ),
    ("ssh_key_add", include_str!("../playbooks/ssh_key_add.yaml")),
    (
        "ssh_key_remove",
        include_str!("../playbooks/ssh_key_remove.yaml"),
    ),
    (
        "ssh_session_terminate",
        include_str!("../playbooks/ssh_session_terminate.yaml"),
    ),
    (
        "fail2ban_enable",
        include_str!("../playbooks/fail2ban_enable.yaml"),
    ),
    (
        "fail2ban_disable",
        include_str!("../playbooks/fail2ban_disable.yaml"),
    ),
    (
        "fail2ban_unban",
        include_str!("../playbooks/fail2ban_unban.yaml"),
    ),
    (
        "fail2ban_ban",
        include_str!("../playbooks/fail2ban_ban.yaml"),
    ),
    (
        "fail2ban_trusted",
        include_str!("../playbooks/fail2ban_trusted.yaml"),
    ),
    ("waf_apply", include_str!("../playbooks/waf_apply.yaml")),
    ("waf_disable", include_str!("../playbooks/waf_disable.yaml")),
    (
        "compose_apply",
        include_str!("../playbooks/compose_apply.yaml"),
    ),
    (
        "compose_down",
        include_str!("../playbooks/compose_down.yaml"),
    ),
    ("compose_up", include_str!("../playbooks/compose_up.yaml")),
    (
        "compose_pull",
        include_str!("../playbooks/compose_pull.yaml"),
    ),
    (
        "compose_host_up",
        include_str!("../playbooks/compose_host_up.yaml"),
    ),
    (
        "compose_host_down",
        include_str!("../playbooks/compose_host_down.yaml"),
    ),
    (
        "compose_host_pull",
        include_str!("../playbooks/compose_host_pull.yaml"),
    ),
    (
        "container_ctl",
        include_str!("../playbooks/container_ctl.yaml"),
    ),
    (
        "container_remove",
        include_str!("../playbooks/container_remove.yaml"),
    ),
    (
        "container_stop_remove",
        include_str!("../playbooks/container_stop_remove.yaml"),
    ),
    ("image_pull", include_str!("../playbooks/image_pull.yaml")),
    (
        "image_remove",
        include_str!("../playbooks/image_remove.yaml"),
    ),
    (
        "volume_remove",
        include_str!("../playbooks/volume_remove.yaml"),
    ),
    (
        "network_remove",
        include_str!("../playbooks/network_remove.yaml"),
    ),
    (
        "network_create",
        include_str!("../playbooks/network_create.yaml"),
    ),
    (
        "volume_create",
        include_str!("../playbooks/volume_create.yaml"),
    ),
    (
        "docker_cleanup",
        include_str!("../playbooks/docker_cleanup.yaml"),
    ),
    ("app_deploy", include_str!("../playbooks/app_deploy.yaml")),
    ("app_destroy", include_str!("../playbooks/app_destroy.yaml")),
    ("app_start", include_str!("../playbooks/app_start.yaml")),
    ("app_stop", include_str!("../playbooks/app_stop.yaml")),
    ("app_update", include_str!("../playbooks/app_update.yaml")),
    ("disk_mount", include_str!("../playbooks/disk_mount.yaml")),
    (
        "disk_unmount",
        include_str!("../playbooks/disk_unmount.yaml"),
    ),
    (
        "disk_remount",
        include_str!("../playbooks/disk_remount.yaml"),
    ),
    (
        "system_cleanup",
        include_str!("../playbooks/system_cleanup.yaml"),
    ),
    (
        "runtime_docker",
        include_str!("../playbooks/runtime_docker.yaml"),
    ),
    ("runtime_php", include_str!("../playbooks/runtime_php.yaml")),
    (
        "runtime_node",
        include_str!("../playbooks/runtime_node.yaml"),
    ),
    (
        "runtime_nginx",
        include_str!("../playbooks/runtime_nginx.yaml"),
    ),
    (
        "runtime_remove",
        include_str!("../playbooks/runtime_remove.yaml"),
    ),
    (
        "php_extension",
        include_str!("../playbooks/php_extension.yaml"),
    ),
    (
        "nginx_version_switch",
        include_str!("../playbooks/nginx_version_switch.yaml"),
    ),
    ("site_backup", include_str!("../playbooks/site_backup.yaml")),
    (
        "site_restore",
        include_str!("../playbooks/site_restore.yaml"),
    ),
    ("db_create", include_str!("../playbooks/db_create.yaml")),
    ("db_drop", include_str!("../playbooks/db_drop.yaml")),
    (
        "db_user_create",
        include_str!("../playbooks/db_user_create.yaml"),
    ),
    (
        "db_user_password",
        include_str!("../playbooks/db_user_password.yaml"),
    ),
    (
        "db_user_drop",
        include_str!("../playbooks/db_user_drop.yaml"),
    ),
    ("db_grant", include_str!("../playbooks/db_grant.yaml")),
    ("db_revoke", include_str!("../playbooks/db_revoke.yaml")),
    ("db_dump", include_str!("../playbooks/db_dump.yaml")),
    ("db_restore", include_str!("../playbooks/db_restore.yaml")),
];

pub fn load() -> Result<Vec<Playbook>> {
    let mut out = Vec::with_capacity(SOURCES.len());
    for (id, text) in SOURCES {
        let pb = Playbook::from_yaml(text)
            .map_err(|e| PlaybookError::Invalid(format!("内置剧本 {id}：{e}")))?;
        out.push(pb);
    }
    Ok(out)
}

pub fn get(id: &str) -> Option<Playbook> {
    SOURCES
        .iter()
        .find(|(key, _)| *key == id)
        .and_then(|(_, text)| Playbook::from_yaml(text).ok())
}

pub fn is_builtin(id: &str) -> bool {
    SOURCES.iter().any(|(key, _)| *key == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_playbooks_are_valid() {
        let all = load().expect("内置剧本必须能加载，否则二进制就是坏的");
        // 数量从 SOURCES 派生：这里不写死 65，避免加剧本时改数字而不是补清单。
        assert_eq!(all.len(), SOURCES.len());
        let mut ids = std::collections::BTreeSet::new();
        for pb in &all {
            pb.validate().unwrap();
            assert!(ids.insert(pb.id.clone()), "内置剧本 id 重复：{}", pb.id);
            assert!(!pb.description.is_empty(), "{} 缺描述", pb.id);
        }
    }

    /// 必须再认证的内置剧本清单。**这是测试侧的单一清单**：具体数量由
    /// `REAUTH_IDS.len()`、`PLAIN_IDS.len()` 与 `CONFIRM_ONLY_IDS.len()` 派生，
    /// 不再写死 44/40/4/21。
    ///
    /// 除 `NON_DANGER_REAUTH_IDS` 里的六个外，其余全部 `danger: true`；
    /// `process_*`（M22-04）三个是 danger + reauth 的进程受控动作。
    /// `compose_apply` 用 A 方案（写盘前内容检查），**不**进清单；
    /// `site_restore` 按设计不纳入（C2c 文件页策略覆盖）。
    ///
    /// Docker 单对象删除（镜像 / 卷 / 网络 / 容器）不在这里：它们是
    /// `danger: true` + `confirm_only: true`，见 `CONFIRM_ONLY_IDS`。
    ///
    /// M22-02：六个 `service_*` 全部 danger + reauth。
    /// M22-04：`process_terminate/kill/renice` 三个全部 danger + reauth。
    /// 宿主 Compose 三个剧本（`compose_host_*`）全部 reauth；down 额外 danger。
    const REAUTH_IDS: &[&str] = &[
        "app_destroy",
        "cert_issue",
        "cert_renew",
        "cert_renew_auto",
        "compose_down",
        "compose_host_down",
        "compose_host_pull",
        "compose_host_up",
        "db_drop",
        "db_grant",
        "db_restore",
        "db_user_drop",
        "db_user_password",
        "disk_mount",
        "disk_remount",
        "disk_unmount",
        "system_cleanup",
        "docker_cleanup",
        "fail2ban_ban",
        "fail2ban_disable",
        "fail2ban_enable",
        "fail2ban_trusted",
        "fail2ban_unban",
        "firewall_allow",
        "firewall_delete",
        "firewall_deny",
        "firewall_disable",
        "firewall_enable",
        "firewall_revert_confirm",
        "firewall_revert_now",
        "php_extension",
        "process_kill",
        "process_renice",
        "process_terminate",
        "runtime_docker",
        "runtime_nginx",
        "runtime_remove",
        "nginx_version_switch",
        "runtime_node",
        "runtime_php",
        "service_disable",
        "service_enable",
        "service_reload",
        "service_restart",
        "service_start",
        "service_stop",
        "site_delete",
        "site_delete_disabled",
        "ssh_harden",
        "ssh_key_add",
        "ssh_key_remove",
        "ssh_port_set",
        "ssh_session_terminate",
        "waf_apply",
        "waf_disable",
    ];

    /// 非 danger 但仍需再认证的剧本（YAML `reauth: true` 或动作 ∈ ACTION_REAUTH）。
    const NON_DANGER_REAUTH_IDS: &[&str] = &[
        "waf_apply",
        "waf_disable",
        "fail2ban_unban",
        "fail2ban_trusted",
        "db_user_password",
        "compose_host_pull",
        "compose_host_up",
    ];

    /// `danger: true` 但不要求当前密码的剧本：前端仍按 danger 二次确认，
    /// 删除对象由用户键入名称确认（YAML `confirm_only: true`）。
    ///
    /// 只收 Docker 单对象删除。批量清理 `docker_cleanup` 仍在 `REAUTH_IDS`。
    /// 这五个的动作不得重新进入 `ACTION_REAUTH`——否则 `confirm_only`
    /// 不能降级动作级再认证，密码提示会回来。
    const CONFIRM_ONLY_IDS: &[&str] = &[
        "container_remove",
        "container_stop_remove",
        "image_remove",
        "network_remove",
        "volume_remove",
    ];

    /// 其余普通剧本。与 `REAUTH_IDS` 一起覆盖全部内置剧本。
    const PLAIN_IDS: &[&str] = &[
        "app_deploy",
        "app_start",
        "app_stop",
        "app_update",
        "backup_dir",
        "compose_apply",
        "compose_pull",
        "compose_up",
        "container_ctl",
        "db_create",
        "db_dump",
        "db_revoke",
        "db_user_create",
        "docker_restart",
        "image_pull",
        "network_create",
        "nginx_test",
        "site_apply",
        "site_backup",
        "site_create",
        "site_disable",
        "site_enable",
        "site_import",
        "site_restore",
        "volume_create",
    ];

    #[test]
    fn reauth_set_matches_the_explicit_id_lists_and_counts_are_derived() {
        let all = load().unwrap();
        let mut actual: Vec<&str> = all
            .iter()
            .filter(|p| p.requires_reauth())
            .map(|p| p.id.as_str())
            .collect();
        actual.sort_unstable();
        let mut expected = REAUTH_IDS.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected, "requires_reauth 清单发生了变化");

        // 数量全部从三份清单派生：加入剧本时补 id，而不是改数字。
        assert_eq!(
            all.len(),
            REAUTH_IDS.len() + PLAIN_IDS.len() + CONFIRM_ONLY_IDS.len(),
            "内置剧本总数必须等于再认证清单 + 普通清单 + 键入确认清单"
        );

        // danger 集合 = 再认证清单 - 非 danger 的再认证剧本 + 键入确认清单；
        // 任何 danger 都必须在三份清单之一里。
        let mut danger: Vec<&str> = all
            .iter()
            .filter(|p| p.danger)
            .map(|p| p.id.as_str())
            .collect();
        danger.sort_unstable();
        let mut expected_danger: Vec<&str> = REAUTH_IDS
            .iter()
            .copied()
            .filter(|id| !NON_DANGER_REAUTH_IDS.contains(id))
            .chain(CONFIRM_ONLY_IDS.iter().copied())
            .collect();
        expected_danger.sort_unstable();
        assert_eq!(danger, expected_danger, "danger 集合与再认证清单不一致");

        for id in NON_DANGER_REAUTH_IDS {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(!pb.danger, "{id} 的前提变了：它应该是非 danger");
            assert!(pb.reauth, "{id} 的 YAML 应显式写 reauth: true");
            assert!(pb.requires_reauth());
        }

        for id in CONFIRM_ONLY_IDS {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.danger, "{id} 必须保留 danger：前端仍要二次确认");
            assert!(
                pb.confirm_only,
                "{id} 的 YAML 必须显式写 confirm_only: true"
            );
            assert!(
                !pb.requires_reauth(),
                "{id} 只该要求键入确认，不该要求当前密码"
            );
            for step in &pb.steps {
                assert!(
                    !crate::actions::action_requires_reauth(&step.action),
                    "{id} 的 step 动作 {} 不得重新进入 ACTION_REAUTH，否则密码提示会回来",
                    step.action
                );
                if let Some(rb) = &step.rollback {
                    assert!(
                        !crate::actions::action_requires_reauth(&rb.action),
                        "{id} 的 rollback 动作 {} 不得重新进入 ACTION_REAUTH，否则密码提示会回来",
                        rb.action
                    );
                }
            }
        }

        for id in PLAIN_IDS {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(!pb.requires_reauth(), "{id} 不该要求再认证");
        }
    }

    /// 五个 Docker 单对象删除：danger + confirm_only、只要键入确认；
    /// `docker_cleanup` 与站点删除等其余 danger 剧本仍要当前密码。
    #[test]
    fn docker_deletes_use_typed_confirmation_instead_of_password() {
        for id in [
            "container_remove",
            "container_stop_remove",
            "image_remove",
            "network_remove",
            "volume_remove",
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.danger, "{id} 必须 danger：前端照旧显示危险标记");
            assert!(pb.confirm_only, "{id} 必须声明 confirm_only: true");
            assert!(!pb.requires_reauth(), "{id} 不该再要当前密码");
        }

        // 批量清理会删命名卷，保持密码门。
        let cleanup = get("docker_cleanup").unwrap();
        assert!(cleanup.danger);
        assert!(
            !cleanup.confirm_only,
            "docker_cleanup 不得声明 confirm_only"
        );
        assert!(cleanup.requires_reauth());

        // 代表性非 Docker danger 剧本也保持密码门。
        for id in [
            "site_delete",
            "app_destroy",
            "firewall_delete",
            "ssh_harden",
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.danger, "{id} 必须 danger");
            assert!(!pb.confirm_only, "{id} 不得声明 confirm_only");
            assert!(pb.requires_reauth(), "{id} 必须保持当前密码门");
        }
    }

    /// 创建网络 / 数据卷：单步、低风险、不需要密码。
    #[test]
    fn docker_create_playbooks_are_plain_single_step_creates() {
        for (id, action) in [
            ("network_create", "network_create"),
            ("volume_create", "volume_create"),
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "容器", "{id} 的分类");
            assert!(!pb.danger, "{id} 是低风险创建，不该标 danger");
            assert!(!pb.reauth, "{id} 的 YAML 不该写 reauth");
            assert!(!pb.requires_reauth(), "{id} 不该要求当前密码");
            assert_eq!(pb.params.len(), 1, "{id} 只有 name 一个参数");
            let name = &pb.params[0];
            assert_eq!(name.name, "name");
            assert!(name.required, "{id} 的 name 必填");
            assert_eq!(name.kind, crate::ParamKind::String);
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            let step = &pb.steps[0];
            assert_eq!(step.action, action);
            assert_eq!(step.args["name"], "{{ params.name }}");
            assert!(step.rollback.is_none(), "创建动作没有回滚");
        }
    }

    /// 文件工作区的「去预演 nginx_test」入口依赖这个内置剧本真的存在。
    /// 它只跑 nginx -t：无参数、无写、无回滚、不需要再认证。
    #[test]
    fn nginx_test_is_a_read_only_single_step_playbook() {
        let pb = get("nginx_test").expect("缺内置剧本 nginx_test");
        assert!(!pb.danger, "nginx -t 只读，不该标 danger");
        assert!(!pb.requires_reauth(), "只读校验不需要再认证");
        assert!(pb.params.is_empty(), "nginx -t 没有参数");
        assert_eq!(pb.steps.len(), 1);
        let step = &pb.steps[0];
        assert_eq!(step.action, "nginx_test");
        assert!(step.rollback.is_none(), "只读动作不需要回滚");
    }

    #[test]
    fn service_playbooks_are_six_single_step_danger_reauth_controls() {
        let cases: &[(&str, &str)] = &[
            ("service_start", "start"),
            ("service_stop", "stop"),
            ("service_restart", "restart"),
            ("service_reload", "reload"),
            ("service_enable", "enable"),
            ("service_disable", "disable"),
        ];
        for (id, op) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "服务", "{id} 的分类");
            assert!(pb.danger, "{id} 必须 danger（决策③：六个 op 统一危险确认）");
            assert!(pb.reauth, "{id} 的 YAML 必须显式 reauth: true");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            let step = &pb.steps[0];
            assert_eq!(step.id, "control", "{id} 的步骤 id");
            assert_eq!(step.action, "service_control", "{id} 的动作");
            assert_eq!(step.args["unit"], "{{ params.unit }}", "{id} 的 unit");
            assert_eq!(step.args["op"], *op, "{id} 的 op");

            let unit = pb
                .params
                .iter()
                .find(|p| p.name == "unit")
                .unwrap_or_else(|| panic!("{id} 缺 unit 参数"));
            assert_eq!(
                unit.kind,
                crate::ParamKind::Unit,
                "{id} 的 unit 必须是 kind: unit"
            );
            assert!(unit.required, "{id} 的 unit 必填");

            let has_confirm = matches!(*op, "enable" | "disable");
            let confirm = pb.params.iter().find(|p| p.name == "confirm_unit");
            if has_confirm {
                let confirm = confirm.unwrap_or_else(|| panic!("{id} 缺 confirm_unit"));
                assert!(confirm.required, "{id} 的 confirm_unit 必填");
                assert_eq!(
                    step.args["confirm_unit"], "{{ params.confirm_unit }}",
                    "{id} 必须把 confirm_unit 传给动作"
                );
            } else {
                assert!(confirm.is_none(), "{id} 不该要求 confirm_unit");
            }
        }

        // 迁移后的 restart 不再读前后日志；诊断由服务页 journal 提供。
        let restart = get("service_restart").unwrap();
        assert!(
            !restart.steps.iter().any(|s| matches!(
                s.action.as_str(),
                "service_status" | "journal_tail" | "wait_active"
            )),
            "service_restart 应是单步 service_control"
        );

        // 文案：start/enable 要说暴露/自启；stop/restart/reload 说中断；
        // disable 说不立即停止但重启后可能不恢复。
        for (id, needle) in [
            ("service_start", "监听端口"),
            ("service_enable", "重启后"),
            ("service_stop", "中断"),
            ("service_restart", "中断"),
            ("service_reload", "短暂不可用"),
            ("service_disable", "不会立即停止"),
        ] {
            let pb = get(id).unwrap();
            assert!(
                pb.description.contains(needle),
                "{id} 的描述要包含 `{needle}`：{}",
                pb.description
            );
        }
    }

    /// M22-04：三个 per-op 进程剧本。单步、danger + reauth、category「进程」，
    /// 参数与动作读取的键一一对应；renice 多一个 nice 增量。
    #[test]
    fn process_playbooks_are_three_single_step_danger_reauth_controls() {
        let cases: &[(&str, &str)] = &[
            ("process_terminate", "terminate"),
            ("process_kill", "kill"),
            ("process_renice", "renice"),
        ];
        for (id, op) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "进程", "{id} 的分类");
            assert!(
                pb.danger,
                "{id} 必须 danger（终止/强制/降优先级都需要二次确认）"
            );
            assert!(pb.reauth, "{id} 的 YAML 必须显式 reauth: true");
            assert!(pb.requires_reauth(), "{id} 的动作 ∈ ACTION_REAUTH");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            let step = &pb.steps[0];
            assert_eq!(step.id, "control", "{id} 的步骤 id");
            assert_eq!(step.action, "process_control", "{id} 的动作");
            assert_eq!(step.args["op"], *op, "{id} 的 op 写死在剧本里");
            for key in ["pid", "name", "start_ticks", "start_time", "confirm"] {
                assert_eq!(
                    step.args[key],
                    format!("{{{{ params.{key} }}}}"),
                    "{id} 必须透传 {key}"
                );
            }

            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            if *op == "renice" {
                assert_eq!(
                    names,
                    vec![
                        "pid",
                        "name",
                        "start_ticks",
                        "start_time",
                        "nice",
                        "confirm"
                    ],
                    "{id} 的参数定义"
                );
                assert_eq!(
                    step.args["nice"], "{{ params.nice }}",
                    "{id} 必须把 nice 增量传给动作"
                );
            } else {
                assert_eq!(
                    names,
                    vec!["pid", "name", "start_ticks", "start_time", "confirm"],
                    "{id} 的参数定义"
                );
                assert!(!step.args.contains_key("nice"), "{id} 不接受 nice");
            }

            for key in ["pid", "name", "start_ticks", "start_time", "confirm"] {
                let p = pb
                    .params
                    .iter()
                    .find(|p| p.name == key)
                    .unwrap_or_else(|| panic!("{id} 缺参数 {key}"));
                assert!(p.required, "{id} 的 {key} 必填");
            }
            let confirm = pb.params.iter().find(|p| p.name == "confirm").unwrap();
            assert!(
                confirm.sensitive,
                "{id} 的 confirm 必须 sensitive，不进审计明文"
            );
            assert!(
                confirm.help.contains("PID:") && confirm.help.contains("不进审计"),
                "{id} 的 confirm 帮助要写清格式与审计清洗：{}",
                confirm.help
            );
            for key in ["pid", "start_ticks", "start_time"] {
                let p = pb.params.iter().find(|p| p.name == key).unwrap();
                assert_eq!(p.kind, crate::ParamKind::Int, "{id} 的 {key} 必须是整数");
            }
        }

        // renice 只接受 1..=19 的增量；YAML 与动作层双重约束。
        let renice = get("process_renice").unwrap();
        let nice = renice.params.iter().find(|p| p.name == "nice").unwrap();
        assert_eq!(nice.kind, crate::ParamKind::Int);
        assert!(nice.help.contains("1-19"), "{}", nice.help);
    }

    /// 磁盘管理三个剧本：单步、danger + reauth、category「磁盘」，参数与
    /// 动作读取的键一一对应，data_dir 来自 `zaobot.data_dir`，超时 120 秒。
    #[test]
    fn disk_playbooks_are_single_step_danger_reauth_controls() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "disk_mount",
                "disk_mount",
                &["device", "target", "fstype", "options", "persist"],
            ),
            ("disk_unmount", "disk_unmount", &["target", "remove_fstab"]),
            (
                "disk_remount",
                "disk_remount",
                &[
                    "device",
                    "old_target",
                    "new_target",
                    "fstype",
                    "options",
                    "persist",
                ],
            ),
        ];
        for &(id, action, params) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "磁盘", "{id} 的分类");
            assert!(pb.danger, "{id} 会改挂载与 /etc/fstab，必须 danger");
            assert!(pb.reauth, "{id} 的 YAML 必须显式 reauth: true");
            assert!(pb.requires_reauth(), "{id} 的动作 ∈ ACTION_REAUTH");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            let step = &pb.steps[0];
            assert_eq!(step.action, action, "{id} 的动作");
            assert_eq!(step.timeout_secs, 120, "{id} 的超时");
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, params.to_vec(), "{id} 的参数定义");
            for &key in params {
                let p = pb
                    .params
                    .iter()
                    .find(|p| p.name == key)
                    .unwrap_or_else(|| panic!("{id} 缺参数 {key}"));
                if key == "fstype" || key == "options" || key == "persist" || key == "remove_fstab"
                {
                    assert!(!p.required, "{id} 的 {key} 应有默认值");
                } else {
                    assert!(p.required, "{id} 的 {key} 必填");
                }
            }
            for &key in params {
                assert_eq!(
                    step.args.get(key).cloned(),
                    Some(format!("{{{{ params.{key} }}}}")),
                    "{id} 必须透传 {key}"
                );
            }
            assert_eq!(
                step.args["data_dir"], "{{ zaobot.data_dir }}",
                "{id} 必须用引擎注入的数据目录"
            );
            assert!(step.rollback.is_none(), "{id} 的回滚由动作内部完成");
        }
    }

    #[test]
    fn builtin_ids_match_file_names() {
        for (id, _) in SOURCES {
            let pb = get(id).expect(id);
            assert_eq!(&pb.id, id, "文件名与 YAML 里的 id 必须一致");
            assert!(is_builtin(id));
        }
        assert!(!is_builtin("backup_dir2"));
    }

    #[test]
    fn backup_playbook_has_safety_net() {
        let pb = get("backup_dir").unwrap();
        // 清理步骤失败不该让整次备份算失败
        let prune = pb.steps.iter().find(|s| s.id == "prune").unwrap();
        assert_eq!(prune.on_error, crate::OnError::Continue);
        // 必须有校验步骤，而且是真断言：`file_stat` 对不存在的路径返回
        // `Ok(exists=false)`，步骤永远是 ok——备份根本没写成功也显示「校验产物 = ok」，
        // 等到要恢复时才发现。`require_path` + `expect: file` 才会真的失败。
        let verify = pb.steps.iter().find(|s| s.id == "verify").unwrap();
        assert_eq!(verify.action, "require_path");
        assert_eq!(verify.args.get("expect").map(String::as_str), Some("file"));
    }

    #[test]
    fn site_create_declares_rollback_on_every_write() {
        let pb = get("site_create").unwrap();
        // 写配置与建软链都必须能被撤销，否则「校验失败」会留下半个站点
        let write = pb.steps.iter().find(|s| s.id == "write_conf").unwrap();
        assert_eq!(write.rollback.as_ref().unwrap().action, "unlink");
        let enable = pb.steps.iter().find(|s| s.id == "enable").unwrap();
        assert_eq!(enable.rollback.as_ref().unwrap().action, "unlink");
        // 校验必须在启用之后：只有被 include 的配置才会被 nginx 检查
        let order: Vec<&str> = pb.steps.iter().map(|s| s.action.as_str()).collect();
        let test_at = order.iter().position(|a| *a == "nginx_test").unwrap();
        let enable_at = order.iter().position(|a| *a == "symlink").unwrap();
        assert!(enable_at < test_at, "先启用再校验");
    }

    #[test]
    fn site_delete_asserts_before_deleting() {
        let pb = get("site_delete").unwrap();
        assert!(pb.danger, "删站必须标记为危险剧本");
        assert_eq!(
            pb.requires.adopted.as_deref(),
            Some("nginx"),
            "没纳管 nginx 就没有站点可删"
        );

        // 前两步必须是 require_path：unlink 幂等，缺了断言就会「成功删掉」一个
        // 根本不存在的站，用户以为删了。
        assert_eq!(pb.steps[0].action, "require_path");
        assert_eq!(pb.steps[1].action, "require_path");

        // disable 的回滚是「恢复同一条软链」，两个参数都不能空——
        // 空 target 的 symlink 会在回滚时造出一条坏链接。
        let disable = pb.steps.iter().find(|s| s.id == "disable").unwrap();
        let rb = disable.rollback.as_ref().expect("停用站点必须能回滚");
        assert_eq!(rb.action, "symlink");
        assert!(
            rb.args.get("target").is_some_and(|v| !v.trim().is_empty()),
            "回滚缺 target"
        );
        assert!(
            rb.args.get("link").is_some_and(|v| !v.trim().is_empty()),
            "回滚缺 link"
        );

        // reload 必须在 remove_conf 之前：先让 nginx 停止服务，再删源文件
        let order: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "check_conf",
                "check_enabled",
                "disable",
                "test",
                "reload",
                "remove_conf",
                "verify"
            ],
            "七步顺序变了要重新想一遍回滚语义"
        );
    }

    /// 未启用站点的删除：只碰 sites-available，不 test、不 reload。
    ///
    /// 与 `site_delete` 的分工：后者要求 sites-enabled 里有一条软链，先摘链、
    /// 校验、reload，再删配置；本剧本的站点从未进入 include 链，删一份不会被
    /// 任何进程读取的文件，reload 只会把无关站点的配置重新读一遍——纯风险。
    ///
    /// `check_disabled` 是列表过期的安全闸：从读到点之间有人启用了这个站，
    /// 删配置会留下一条指向空气的启用链接，下一次 reload 才炸。
    #[test]
    fn site_delete_disabled_only_removes_the_unloaded_conf() {
        let pb = get("site_delete_disabled").expect("缺内置剧本 site_delete_disabled");
        assert_eq!(pb.name, "删除未启用站点");
        assert_eq!(pb.category, "站点");
        assert!(pb.danger, "删配置必须标记为危险剧本");
        assert!(pb.reauth, "YAML 必须显式 reauth: true");
        assert!(pb.requires_reauth());
        assert_eq!(
            pb.requires.adopted.as_deref(),
            Some("nginx"),
            "没纳管 nginx 就没有站点可删"
        );

        // 参数只有 domain / site_root；不 reload 就不该有 nginx_unit。
        let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["domain", "site_root"]);
        let domain = pb.params.iter().find(|p| p.name == "domain").unwrap();
        assert_eq!(domain.kind, crate::ParamKind::Domain);
        assert!(domain.required, "domain 必填");
        let site_root = pb.params.iter().find(|p| p.name == "site_root").unwrap();
        assert_eq!(site_root.kind, crate::ParamKind::Path);
        assert!(site_root.required, "site_root 必填");
        assert_eq!(
            site_root.default.as_deref(),
            Some("/var/lib/zaobot/nginx"),
            "默认与 site_delete 的站点目录一致"
        );

        let order: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            vec!["check_conf", "check_disabled", "remove_conf", "verify"],
            "顺序变了要重新想一遍：删配置前必须确认站点仍未启用"
        );
        let actions: Vec<&str> = pb.steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(
            actions,
            vec!["require_path", "require_path", "unlink", "require_path"]
        );

        // 两个前提都必须在删配置之前，而且都是 input（预演也真查）：
        // 预演放行一个已启用的站，真跑删掉配置才发现，配置已经回不来了。
        let check_conf = &pb.steps[0];
        assert_eq!(check_conf.action, "require_path");
        assert_eq!(check_conf.args["expect"], "file");
        assert!(check_conf.args["path"].contains("/sites-available/"));
        assert!(
            !check_conf.args.contains_key("origin"),
            "check_conf 是前提，预演也必须真查"
        );
        let check_disabled = &pb.steps[1];
        assert_eq!(check_disabled.action, "require_path");
        assert_eq!(check_disabled.args["expect"], "absent");
        assert!(
            check_disabled.args["path"].contains("/sites-enabled/"),
            "check_disabled 查的是启用链接：{:?}",
            check_disabled.args["path"]
        );
        assert!(
            !check_disabled.args.contains_key("origin"),
            "check_disabled 是前提，预演也必须真查；列表过时不能删配置"
        );
        assert!(
            order.iter().position(|id| *id == "check_disabled")
                < order.iter().position(|id| *id == "remove_conf"),
            "先确认未启用再删配置"
        );

        // 唯一改盘的一步只删 sites-available；verify 断言的是它的产物。
        let remove = &pb.steps[2];
        assert_eq!(remove.action, "unlink");
        assert!(remove.args["path"].contains("/sites-available/"));
        assert!(
            !remove.args["path"].contains("/sites-enabled/"),
            "删配置不能碰 sites-enabled：那是启用中的链接"
        );
        let verify = &pb.steps[3];
        assert_eq!(verify.id, "verify");
        assert_eq!(verify.args["expect"], "absent");
        assert_eq!(verify.args["origin"], "output");
        assert!(verify.args["path"].contains("/sites-available/"));

        // 未加载的配置不需要 test / reload，也不该碰 sites-enabled 或服务单元。
        for s in &pb.steps {
            assert!(
                !matches!(s.action.as_str(), "nginx_test" | "nginx_reload" | "symlink"),
                "步骤 {} 用了 `{}`：未启用站点不在 include 链里，删配置不需要 reload",
                s.id,
                s.action
            );
            assert!(
                s.rollback.is_none(),
                "步骤 {} 声明了回滚：已删配置无法恢复，不做假回滚",
                s.id
            );
        }
    }

    /// 列表过期时拒绝删除：sites-enabled 里已经出现同名条目，`check_disabled`
    /// 必须让预演和真跑都停住，且不删 sites-available 的配置。
    #[tokio::test]
    async fn site_delete_disabled_refuses_when_the_site_is_enabled() {
        use crate::{Engine, Ownership, RunStatus};
        use std::collections::BTreeMap;
        use std::sync::Arc;
        use zaobot_tools::{CommandRunner, MockRunner};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("zaobot-site-delete-disabled-{nonce}"));
        let available = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        std::fs::create_dir_all(&available).unwrap();
        std::fs::create_dir_all(&enabled).unwrap();
        let conf = available.join("off.test.conf");
        std::fs::write(&conf, "server {}\n").unwrap();
        // 读了列表之后、点删除之前，站点被启用了：启用目录里出现了同名条目。
        std::fs::write(enabled.join("off.test.conf"), "server {}\n").unwrap();

        let mock = Arc::new(MockRunner::new());
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_ownership(Ownership::permissive().adopting(vec!["nginx".to_string()]));
        let params = BTreeMap::from([
            ("domain".to_string(), "off.test".to_string()),
            ("site_root".to_string(), root.to_string_lossy().to_string()),
        ]);
        let pb = get("site_delete_disabled").unwrap();

        // 预演也要拦下来：放预演通过，用户会以为真跑也会成功。
        for dry in [true, false] {
            let r = e.run(&pb, params.clone(), dry).await.unwrap();
            assert_eq!(r.status, RunStatus::Failed, "dry={dry}: {:?}", r.steps);
            assert_eq!(r.steps[1].id, "check_disabled", "dry={dry}");
            assert_eq!(r.steps[1].status, "failed", "dry={dry}: {:?}", r.steps);
            assert_eq!(r.steps[2].status, "skipped", "dry={dry}");
            assert!(conf.exists(), "dry={dry}：拒绝后配置必须原样保留");
        }
        assert!(mock.calls().is_empty(), "{:?}", mock.calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 导入剧本的顺序。前三步都是「不该做就别做」的检查，第四步才动手。
    ///
    /// 具体理由写进了 YAML 注释，这里钉住结果：改顺序的人必须先看那段注释。
    #[test]
    fn site_import_asserts_before_writing() {
        let pb = get("site_import").unwrap();
        assert_eq!(pb.requires.adopted.as_deref(), Some("nginx"));
        assert!(!pb.danger, "导入只新建文件，不该按「危险」要求二次确认");

        // check_source 在最前：源不存在时不该在 ZaoBot 目录里建任何东西。
        // check_conflict 在 mkdir_p 之前：冲突是「不该做」，不是「做失败了」。
        // ensure_dir 在 copy 之前：file_copy 不替你建父目录。
        // verify 在最后：它断言的是 copy 的产物。
        let order: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "check_source",
                "check_conflict",
                "ensure_dir",
                "copy",
                "verify"
            ],
            "五步顺序变了要重新想一遍每一步的前置条件"
        );

        assert_eq!(pb.steps[0].action, "require_path");
        // `exists` 而不是 `file`：宿主 sites-enabled 里的路径多是软链，而
        // `require_path` 用 symlink_metadata 不跟随，写 `file` 会把最常见的
        // 导入源拒掉。类型检查交给 file_copy（它跟随软链后判 is_file）。
        assert_eq!(pb.steps[0].args["expect"], "exists");
        // 目标已存在必须当场失败，所以是 absent；它查的是外部事实，预演也查
        assert_eq!(pb.steps[1].action, "require_path");
        assert_eq!(pb.steps[1].args["expect"], "absent");
        assert!(
            !pb.steps[1].args.contains_key("origin"),
            "check_conflict 是前提，预演也必须真查（origin 默认就是 input，别改成 output）"
        );

        // verify 断言的是本剧本的产物：不标 output，预演会卡在这里
        assert_eq!(pb.steps[4].args["origin"], "output");
    }

    /// **ADR-011 决策二 / 决策五的唯一守卫。**
    ///
    /// 导入是「复制一份配置」，不是「接管一个站」。顺手 enable 会让 nginx 同时
    /// 加载宿主 sites-enabled 里那条和 ZaoBot 这条，同 server_name 同端口 →
    /// conflicting server name，实际生效哪个取决于 include 顺序；顺手 reload
    /// 又会把宿主那些站一起重新加载。用户看到的是「导入成功」，行为却不确定。
    ///
    /// 将来谁觉得「导入时顺手启用多方便」，这条会红。
    #[test]
    fn site_import_never_enables_or_reloads() {
        let pb = get("site_import").unwrap();
        for s in &pb.steps {
            assert!(
                !matches!(s.action.as_str(), "symlink" | "nginx_test" | "nginx_reload"),
                "导入剧本里有 `{}` 步骤（{}）：导入只写 sites-available，不建软链、不校验、不 reload",
                s.action,
                s.id
            );
            if let Some(rb) = &s.rollback {
                assert!(
                    !matches!(rb.action.as_str(), "symlink" | "nginx_reload"),
                    "回滚 {} 用了 `{}`：回滚也不该启用站点或 reload",
                    s.id,
                    rb.action
                );
            }
        }

        // 产物路径只能在 sites-available 下。写进 sites-enabled 等于绕过软链
        // 直接启用，和「顺手 enable」是同一件事，只是更难看。
        let copy = pb.steps.iter().find(|s| s.id == "copy").unwrap();
        let to = &copy.args["to"];
        assert!(to.contains("/sites-available/"), "{to}");
        assert!(!to.contains("/sites-enabled/"), "{to}");
    }

    /// copy 必须能被撤销：verify 失败之后若留着那个文件，用户重试会撞上
    /// 「目标已存在」——而那个文件正是上一次留下的。
    #[test]
    fn site_import_copy_rollback_unlinks_the_new_file() {
        let pb = get("site_import").unwrap();
        let copy = pb.steps.iter().find(|s| s.id == "copy").unwrap();
        assert_eq!(copy.action, "file_copy");

        let rb = copy.rollback.as_ref().expect("copy 必须能回滚");
        assert_eq!(rb.action, "unlink");
        assert_eq!(
            rb.args.get("path").map(String::as_str),
            Some(copy.args["to"].as_str()),
            "回滚要删的必须正是刚写出来的那个文件"
        );

        // header 里的标记是 `crates/sites` 的 ZAOBOT_MARK 判据：没有它，导入的站
        // 在站点列表里不算「ZaoBot 管理的站」（ADR-011 决策七）。
        let header = &copy.args["header"];
        assert!(
            header.contains("由 ZaoBot 生成"),
            "header 缺 ZaoBot 标记：{header}"
        );
        assert!(
            header.contains("尚未启用"),
            "header 要说明导入后还没启用：{header}"
        );
    }

    /// 启用剧本的顺序：两个前提 → 建目录 → 改盘 → 校验 → 生效 → 断言。
    ///
    /// 每一步的前置依赖不同，具体理由写在 YAML 注释里；这里钉住结果，
    /// 改顺序的人必须先回去读那段注释。
    ///
    /// 六步而不是七步：`check_not_enabled` 被去掉了，见下一条测试。
    #[test]
    fn site_enable_checks_before_linking() {
        let pb = get("site_enable").unwrap();
        assert_eq!(pb.requires.adopted.as_deref(), Some("nginx"));
        // 启用只建一条软链，不删东西、不覆盖配置内容——不该按「危险」要求二次确认
        assert!(!pb.danger, "启用站点不删数据，不该标记为危险剧本");

        let order: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "check_conf",
                "ensure_dir",
                "enable",
                "test",
                "reload",
                "verify"
            ],
            "六步顺序变了要重新想一遍每一步的前置条件"
        );

        // 改盘只有 enable 一步；它之前不能有任何写动作，之后才有校验与重载。
        let actions: Vec<&str> = pb.steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(actions[0], "require_path");
        assert_eq!(actions[1], "mkdir_p");
        assert_eq!(actions[2], "symlink");
        // 先校验再重载：语法错的时候不该让 nginx 去读
        assert_eq!(actions[3], "nginx_test");
        assert_eq!(actions[4], "nginx_reload");
    }

    /// 前提类断言在预演里真查，产物类断言推迟。两个方向都要钉：
    /// 只钉一个的话，`origin` 写反（check_conf 标 output）会让预演通过而真跑
    /// 第一步就失败；反过来 verify 标 input 会让预演永远卡在最后一步。
    #[test]
    fn site_enable_separates_input_assertions_from_output() {
        let pb = get("site_enable").unwrap();

        let check = &pb.steps[0];
        assert_eq!(check.action, "require_path");
        // `file` 而不是 `exists`：exists 会放行目录，symlink 到目录上不报错，
        // 要等 nginx 读到才炸。
        assert_eq!(check.args["expect"], "file");
        assert!(
            !check.args.contains_key("origin"),
            "check_conf 是前提，预演也必须真查（origin 默认就是 input，别改成 output）"
        );

        // verify 断言的是 enable 造出来的链接，不是配置本身——类型必须是 symlink：
        // 普通文件放在 sites-enabled 里也会被 nginx 读到，但那种「启用」
        // 不是这个剧本做的，site_delete 的 unlink 也收不回来。
        let verify = pb.steps.last().unwrap();
        assert_eq!(verify.id, "verify");
        assert_eq!(verify.args["expect"], "symlink");
        assert_eq!(verify.args["origin"], "output");
    }

    /// **没有 `check_not_enabled`。** 这条守着一个具体的死路：
    ///
    /// `symlink` 已经处理了「目标已存在」（软链覆盖、普通文件拒），再加一道
    /// `absent` 得到的信息量是零；而 ZaoBot 没有「停用」剧本，报「已启用」
    /// 会让用户想启用被拒、想停用也没入口。报错必须给出路。
    ///
    /// 将来谁觉得「重复启用该拦一下」把这一步加回来，这条会红。
    #[test]
    fn site_enable_has_no_already_enabled_guard() {
        let pb = get("site_enable").unwrap();

        assert!(
            !pb.steps.iter().any(|s| s.id == "check_not_enabled"),
            "启用不该拒绝「已启用」——覆盖是幂等的，加一道检查信息量为零。\
             （写这条时 ZaoBot 还没有停用剧本，那是另一个理由；site_disable 补上之后\
             这条仍然成立，因为「启用」本来就该幂等：用户点两次不该报错）"
        );
        // 用 expect 表达时也一样要拦住：换个体检方式不改变语义
        assert!(
            !pb.steps.iter().any(|s| {
                s.action == "require_path"
                    && s.args.get("expect").map(String::as_str) == Some("absent")
            }),
            "任何一个 expect: absent 在这里都会变成「已启用」的拒绝理由"
        );
        // 反过来确认这条路真的是靠 symlink 的幂等性兜住的
        let enable = pb.steps.iter().find(|s| s.id == "enable").unwrap();
        assert_eq!(enable.action, "symlink");
    }

    /// enable 的回滚必须是「撤掉刚建的那条链」，且只撤它。
    ///
    /// 回滚路径必须与 args.link 完全一致：写成 sites-available 里的配置文件，
    /// 就是「启用失败顺手把用户的配置删了」——比不启用糟得多。
    #[test]
    fn site_enable_rollback_unlinks_only_the_link() {
        let pb = get("site_enable").unwrap();
        let enable = pb.steps.iter().find(|s| s.id == "enable").unwrap();

        let rb = enable.rollback.as_ref().expect("改盘的一步必须能回滚");
        assert_eq!(rb.action, "unlink");
        assert_eq!(
            rb.args.get("path").map(String::as_str),
            Some(enable.args["link"].as_str()),
            "回滚要删的必须正是刚建出来的那条链接"
        );
        // 链接与目标是两个不同的文件：一个是 sites-enabled 下的链，一个是配置本体
        assert_ne!(enable.args["link"], enable.args["target"]);
        assert!(enable.args["link"].contains("/sites-enabled/"));
        assert!(enable.args["target"].contains("/sites-available/"));
    }

    /// 与 `site_create` 的分界线：启用**不改配置内容**。
    ///
    /// 这条是导入功能的整个价值所在——`site_create` 会 file_write 覆盖掉从宿主
    /// 带过来的证书路径与 snippet include，而那些改一下就会让站点下线。
    /// 所以两个剧本不能合并，也不能让 site_enable 借用 site_create。
    #[test]
    fn site_enable_never_writes_config() {
        let pb = get("site_enable").unwrap();
        for s in &pb.steps {
            assert!(
                !matches!(s.action.as_str(), "file_write" | "file_copy"),
                "启用剧本里有 `{}` 步骤（{}）：启用只建软链，不动配置内容",
                s.action,
                s.id
            );
        }

        // 对照：site_create 正是靠写配置（B-01 起是 site_write 动作）覆盖配置的，
        // 所以它不能拿来启用导入的站
        let create = get("site_create").unwrap();
        assert!(
            create
                .steps
                .iter()
                .any(|s| matches!(s.action.as_str(), "file_write" | "site_write")),
            "site_create 是复合动作（写配置 + 启用）；它不再写配置的话，这条分界线要重新画"
        );
    }

    /// 停用剧本的顺序：两个前提 → 摘链 → 校验 → 生效 → 断言。
    ///
    /// 它是 `site_enable` 的镜像，少一步 `ensure_dir`、多一道「必须已启用」的前提。
    /// 每一步的前置依赖写进了 YAML 注释；这里钉住结果。
    #[test]
    fn site_disable_checks_before_unlinking() {
        let pb = get("site_disable").unwrap();
        assert_eq!(
            pb.requires.adopted.as_deref(),
            Some("nginx"),
            "没纳管 nginx 就没有站可停"
        );
        // 停用只摘一条软链，配置留在盘上，改天点「启用」就回来——不是危险操作，
        // 不该像 site_delete 那样要求用户抄域名二次确认。
        assert!(!pb.danger, "停用不删数据，不该标记为危险剧本");

        let order: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "check_conf",
                "check_enabled",
                "disable",
                "test",
                "reload",
                "verify"
            ],
            "六步顺序变了要重新想一遍每一步的前置条件"
        );

        // 两个前提都必须在摘链之前：unlink 是幂等的，缺了它们，
        // 「停用一个不存在的域名」会显示成功。
        assert_eq!(pb.steps[0].action, "require_path");
        assert_eq!(pb.steps[1].action, "require_path");
        assert_eq!(pb.steps[2].action, "unlink");
        // 先校验再重载：别让 nginx 去读一个还没验过的盘面
        assert_eq!(pb.steps[3].action, "nginx_test");
        assert_eq!(pb.steps[4].action, "nginx_reload");
    }

    /// **「停用 ≠ 删除」的唯一守卫。**
    ///
    /// 这个剧本的全部价值就在「配置留着」：`site_delete` 已经有能力删配置，
    /// 停用再删一次就等于把两个剧本合并了，而删掉的配置是回不来的。
    /// 将来谁觉得「顺手清理掉多干净」，这条会红。
    #[test]
    fn site_disable_never_removes_config() {
        let pb = get("site_disable").unwrap();

        assert!(
            !pb.steps.iter().any(|s| s.id == "remove_conf"),
            "停用剧本里出现了 remove_conf：那是 site_delete 的步骤，删掉的配置回不来"
        );

        for s in &pb.steps {
            // 任何写 / 删动作都不能指向 sites-available：那份文件是「还能启用回来」
            // 的唯一依据。读它（check_conf）可以，动它不行。
            let touches_available = s.args.iter().any(|(_, v)| v.contains("/sites-available/"));
            if touches_available {
                assert!(
                    !matches!(
                        s.action.as_str(),
                        "unlink" | "file_write" | "file_copy" | "rename"
                    ),
                    "步骤 {} 用 `{}` 动了 sites-available：停用只摘 sites-enabled 的链接",
                    s.id,
                    s.action
                );
            }
            // 本剧本不写配置内容——要改内容用「新建站点」（它会 upsert）。
            assert!(
                !matches!(s.action.as_str(), "file_write" | "file_copy"),
                "停用剧本里有 `{}` 步骤（{}）：停用不动配置内容",
                s.action,
                s.id
            );
        }
    }

    /// `check_enabled` 必须是 `expect: symlink`，不能是 `exists`。
    ///
    /// 反例：用户在 sites-enabled 里手工放了一个**普通文件** `foo.com.conf`
    /// （cp 而不是 ln -s 过来的）。`exists` 会放行 → unlink 把那个文件删了 →
    /// 回滚的 symlink 只能造回一条软链。文件回来了，但**类型变了**，不是原状；
    /// 若内容只存在于那个文件里，连内容都没了。断言类型才是安全的。
    #[test]
    fn site_disable_requires_a_symlink_not_just_existence() {
        let pb = get("site_disable").unwrap();
        let check = pb.steps.iter().find(|s| s.id == "check_enabled").unwrap();

        assert_eq!(check.action, "require_path");
        assert_eq!(
            check.args["expect"], "symlink",
            "exists 会放行普通文件，unlink 之后回滚只能造回软链——类型被换了"
        );
        // 这是前提，不是产物：预演也要真查，否则预演通过而真跑第一步就失败
        assert!(
            !check.args.contains_key("origin"),
            "check_enabled 是前提，预演必须真查"
        );

        // 顺序也要钉：这道断言是给 disable 的回滚兜底的，放到 unlink 之后就失效了
        let ids: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        let at = ids.iter().position(|id| *id == "check_enabled").unwrap();
        assert!(
            at < ids.iter().position(|id| *id == "disable").unwrap(),
            "先确认再摘链"
        );
    }

    /// disable 的回滚必须是「把同一条链接放回去」，且两个参数都不能空。
    ///
    /// 空 target 的 symlink 会在回滚时造出一条指向空气的坏链；写成 sites-available
    /// 里的配置文件，就是「停用失败顺手把用户的配置删了」——比不停用糟得多。
    #[test]
    fn site_disable_rollback_restores_the_link() {
        let pb = get("site_disable").unwrap();
        let disable = pb.steps.iter().find(|s| s.id == "disable").unwrap();

        let rb = disable.rollback.as_ref().expect("摘链这一步必须能回滚");
        assert_eq!(rb.action, "symlink");
        assert!(
            rb.args.get("target").is_some_and(|v| !v.trim().is_empty()),
            "回滚缺 target"
        );
        assert!(
            rb.args.get("link").is_some_and(|v| !v.trim().is_empty()),
            "回滚缺 link"
        );

        // 摘的与放回的必须是同一个路径，否则回滚等于换了个文件
        assert_eq!(
            rb.args.get("link").map(String::as_str),
            Some(disable.args["path"].as_str()),
            "回滚要恢复的必须正是被摘掉的那条链接"
        );
        // target 指向 sites-available 的配置本体：链接恢复后要能被 nginx 读到
        assert!(rb.args["target"].contains("/sites-available/"));
        // target 由 domain 参数拼出来：写死域名的回滚会把链接指向别人的配置
        assert_eq!(pb.params[0].name, "domain");
        assert!(rb.args["target"].contains("{{ params.domain }}"));
    }

    /// 前提类断言在预演里真查，产物类断言推迟。两个方向都要钉。
    #[test]
    fn site_disable_verify_is_an_output_assertion() {
        let pb = get("site_disable").unwrap();

        let check = &pb.steps[0];
        assert_eq!(check.args["expect"], "file");
        assert!(
            !check.args.contains_key("origin"),
            "check_conf 是前提，预演也必须真查（origin 默认就是 input，别改成 output）"
        );

        let verify = pb.steps.last().unwrap();
        assert_eq!(verify.id, "verify");
        // absent 而不是 file_stat：file_stat 对不存在的路径返回 Ok(exists=false)，
        // 「摘掉了」和「权限问题静默残留」它分不出来。
        assert_eq!(verify.args["expect"], "absent");
        assert_eq!(verify.args["origin"], "output");
        // 验的是链接没了，不是配置没了——配置必须还在
        assert!(verify.args["path"].contains("/sites-enabled/"));
    }

    #[test]
    fn cert_renew_defaults_to_check_only() {
        let pb = get("cert_renew").unwrap();
        assert_eq!(
            pb.defaults()["check_only"],
            "true",
            "默认必须只做 certbot --dry-run"
        );
        assert!(
            !pb.defaults().contains_key("trial"),
            "参数名是 check_only：trial/dry_run 会与引擎的预演混淆"
        );
        assert_eq!(pb.steps[0].timeout_secs, 300);
        assert!(pb.danger, "证书操作应标记为危险剧本");
    }

    /// 自动续期剧本：真实续期后必须接 nginx_test → nginx_reload。
    ///
    /// 这条钉住两件事：`certbot_renew` 的 check_only 固定为 false（自动路径
    /// 不能退化成 dry-run），以及失败时不能跳过校验/重载直接报成功。
    #[test]
    fn cert_renew_auto_renews_then_tests_and_reloads_nginx() {
        let pb = get("cert_renew_auto").expect("缺内置剧本 cert_renew_auto");
        assert_eq!(pb.category, "证书");
        assert!(pb.danger, "自动续期会替换生产证书，必须 danger");
        assert!(pb.reauth, "YAML 必须显式 reauth: true");
        assert!(pb.requires_reauth(), "certbot_renew 动作本身就要求再认证");

        let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["cert_name"], "只接受 certbot 证书名");
        let cert_name = &pb.params[0];
        assert!(cert_name.required, "自动续期必须指定证书名");
        assert_eq!(cert_name.kind, crate::ParamKind::String);

        let ids: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["renew", "test", "reload"],
            "顺序必须是续期 → 校验 → 重载"
        );
        let actions: Vec<&str> = pb.steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(actions, vec!["certbot_renew", "nginx_test", "nginx_reload"]);

        let renew = &pb.steps[0];
        assert_eq!(renew.args["cert_name"], "{{ params.cert_name }}");
        assert_eq!(
            renew.args["check_only"], "false",
            "自动续期不能传 --dry-run"
        );
        assert_eq!(renew.timeout_secs, 300);
        assert!(
            !renew.args.contains_key("unit"),
            "证书续期与 nginx 单元无关"
        );

        assert_eq!(pb.steps[1].args.len(), 0, "nginx_test 不需要参数");
        assert_eq!(pb.steps[2].args.len(), 0, "nginx_reload 默认单元是 nginx");
        for step in &pb.steps {
            assert!(step.rollback.is_none(), "步骤 {} 不该声明回滚", step.id);
        }
    }

    /// `cert_issue` 先把 webroot 建出来再调 certbot；预演不调用 certbot 由
    /// 动作层保证（引擎的 dry 参数）。参数必须与动作读取的键一一对应。
    #[test]
    fn cert_issue_prepares_webroot_and_declares_its_params() {
        let pb = get("cert_issue").expect("缺内置剧本 cert_issue");
        assert!(pb.danger);
        assert_eq!(pb.category, "证书");
        let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "domain",
                "webroot",
                "email",
                "staging",
                "server",
                "ca_bundle",
                "config_dir",
                "work_dir",
                "logs_dir"
            ]
        );
        assert_eq!(pb.steps.len(), 2);
        assert_eq!(pb.steps[0].action, "mkdir_p");
        assert_eq!(pb.steps[0].args["path"], "{{ params.webroot }}");
        assert_eq!(pb.steps[1].action, "certbot_issue");
        assert_eq!(pb.steps[1].timeout_secs, 300);
        for key in [
            "domain",
            "webroot",
            "email",
            "staging",
            "config_dir",
            "work_dir",
            "logs_dir",
        ] {
            assert_eq!(
                pb.steps[1].args[key],
                format!("{{{{ params.{key} }}}}"),
                "参数 {key} 必须原样透传"
            );
        }
    }

    /// 五个防火墙剧本：全部 danger、单步、动作与参数都对得上。
    ///
    /// 这些剧本把危险动作直接暴露给界面，`danger: false` 会让前端跳过二次确认；
    /// 参数少一个（例如 firewall_enable 的 zaobot_port）则动作在启用前补不了
    /// 面板放行规则——用户会被锁在面板外面。
    #[test]
    fn firewall_playbooks_are_dangerous_single_step_and_declare_params() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "firewall_allow",
                "firewall_rule",
                &["manager", "port", "protocol", "from"],
            ),
            (
                "firewall_deny",
                "firewall_rule",
                &[
                    "manager",
                    "port",
                    "protocol",
                    "from",
                    "zaobot_port",
                    "revert_after_secs",
                ],
            ),
            (
                "firewall_delete",
                "firewall_rule",
                &["manager", "port", "protocol", "from", "zaobot_port"],
            ),
            (
                "firewall_enable",
                "firewall_toggle",
                &["manager", "zaobot_port", "revert_after_secs"],
            ),
            ("firewall_disable", "firewall_toggle", &["manager"]),
        ];

        for (id, action, params) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.danger, "{id} 必须标记为 danger");
            assert_eq!(pb.category, "安全", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(&pb.steps[0].action, action, "{id} 的动作");
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(&names, params, "{id} 的参数定义");
            assert!(
                pb.params
                    .iter()
                    .find(|p| p.name == "manager")
                    .unwrap()
                    .required,
                "{id} 的 manager 必须必填"
            );
            // 动作层要求 operation / enable 常量；剧本里写死，不允许调用方改
            if *action == "firewall_rule" {
                let op = match *id {
                    "firewall_allow" => "allow",
                    "firewall_deny" => "deny",
                    _ => "delete",
                };
                assert_eq!(pb.steps[0].args["operation"], op, "{id} 的操作");
            } else {
                assert_eq!(
                    pb.steps[0].args["enable"],
                    if *id == "firewall_enable" {
                        "true"
                    } else {
                        "false"
                    }
                );
            }
            // ADR-037：会挂自动回滚的两个剧本必须把面板真实数据目录传给动作。
            if matches!(*id, "firewall_deny" | "firewall_enable") {
                assert_eq!(
                    pb.steps[0].args["data_dir"], "{{ zaobot.data_dir }}",
                    "{id} 必须用引擎注入的数据目录"
                );
            }
        }
    }

    /// ADR-037 的两个新剧本：danger + reauth、单步，参数与 data_dir 都对得上。
    #[test]
    fn firewall_revert_playbooks_are_dangerous_single_step_controls() {
        for (id, action) in [
            ("firewall_revert_confirm", "firewall_revert_confirm"),
            ("firewall_revert_now", "firewall_revert_now"),
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "安全", "{id} 的分类");
            assert!(pb.danger, "{id} 必须 danger");
            assert!(pb.reauth, "{id} 的 YAML 必须显式 reauth: true");
            assert!(pb.requires_reauth(), "{id} 的动作 ∈ ACTION_REAUTH");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            let step = &pb.steps[0];
            assert_eq!(step.action, action, "{id} 的动作");
            assert_eq!(step.args["id"], "{{ params.id }}", "{id} 必须透传 id");
            assert_eq!(
                step.args["data_dir"], "{{ zaobot.data_dir }}",
                "{id} 必须用引擎注入的数据目录"
            );
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, vec!["id"], "{id} 的参数定义");
            assert!(pb.params[0].required, "{id} 的 id 必填");
            assert_eq!(step.timeout_secs, 30, "{id} 的超时");
        }
    }

    /// 五个 SSH 剧本：全部 danger、单步、动作与参数都对得上。
    ///
    /// SSH 是远程入口。`danger: false` 会让前端跳过二次确认；参数少一个
    /// （例如 ssh_port_set 的 port）动作会当场报缺参，但用户已经点过一次
    /// 执行——守卫要拦在确认之前。C34-01 的「终止会话」还额外要求 reauth。
    #[test]
    fn ssh_playbooks_are_dangerous_single_step_and_declare_params() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "ssh_harden",
                "ssh_harden",
                &[
                    "permit_root_login",
                    "password_authentication",
                    "pubkey_authentication",
                    "allowed_sources",
                    "revert_after_secs",
                ],
            ),
            (
                "ssh_port_set",
                "ssh_port_set",
                &["port", "revert_after_secs"],
            ),
            ("ssh_key_add", "ssh_key_add", &["pubkey", "user"]),
            ("ssh_key_remove", "ssh_key_remove", &["index", "user"]),
            ("ssh_session_terminate", "ssh_session_terminate", &["tty"]),
        ];

        for (id, action, params) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.danger, "{id} 必须标记为 danger");
            assert_eq!(pb.category, "安全", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(&pb.steps[0].action, action, "{id} 的动作");
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(&names, params, "{id} 的参数定义");
        }

        // C34-01：终止会话除了 danger 还必须显式 reauth，单步透传 tty。
        let terminate = get("ssh_session_terminate").unwrap();
        assert!(terminate.danger, "终止会话必须 danger");
        assert!(terminate.reauth, "终止会话的 YAML 必须显式 reauth: true");
        assert!(terminate.requires_reauth(), "动作 ∈ ACTION_REAUTH");
        assert_eq!(terminate.steps.len(), 1, "应是单步剧本");
        assert_eq!(terminate.steps[0].action, "ssh_session_terminate");
        assert_eq!(terminate.steps[0].args["tty"], "{{ params.tty }}");
        assert_eq!(terminate.steps[0].timeout_secs, 30);
        assert_eq!(terminate.params.len(), 1);
        assert_eq!(terminate.params[0].name, "tty");
        assert!(terminate.params[0].required, "tty 必填");

        // harden 的三个配置参数都是可选的：至少一项由动作层检查。port / pubkey /
        // index 是必填，缺了没法执行；C17-01 起公钥剧本的 user 可省略（默认 root）。
        let harden = get("ssh_harden").unwrap();
        assert!(harden.params.iter().all(|p| !p.required));
        assert_eq!(
            harden.steps[0].args["allowed_sources"], "{{ params.allowed_sources }}",
            "ssh_harden 必须把允许来源传给动作"
        );
        let port_set = get("ssh_port_set").unwrap();
        for p in &port_set.params {
            assert_eq!(
                p.required,
                p.name == "port",
                "ssh_port_set 的参数 {} 必填性",
                p.name
            );
        }
        assert_eq!(
            port_set
                .params
                .iter()
                .find(|p| p.name == "revert_after_secs")
                .and_then(|p| p.default.as_deref()),
            Some("600"),
            "自动回滚等待默认 600 秒"
        );

        // ADR-057：只有 port/harden 挂防自锁回滚；记录要落在面板数据目录。
        for id in ["ssh_harden", "ssh_port_set"] {
            let step = &get(id).unwrap().steps[0];
            assert_eq!(
                step.args["data_dir"], "{{ zaobot.data_dir }}",
                "{id} 必须用引擎注入的数据目录"
            );
            assert_eq!(
                step.args["revert_after_secs"], "{{ params.revert_after_secs }}",
                "{id} 必须把回滚等待时间传给动作"
            );
        }
        // 公钥增删不在 v1 范围内：剧本不得传回滚参数。
        for id in ["ssh_key_add", "ssh_key_remove"] {
            let step = &get(id).unwrap().steps[0];
            assert!(!step.args.contains_key("data_dir"), "{id} 不挂自动回滚");
            assert!(
                !step.args.contains_key("revert_after_secs"),
                "{id} 不挂自动回滚"
            );
        }
        for id in ["ssh_key_add", "ssh_key_remove"] {
            for p in &get(id).unwrap().params {
                assert_eq!(
                    p.required,
                    p.name != "user",
                    "{id} 的参数 {} 必填性",
                    p.name
                );
            }
        }
    }

    /// 四个 fail2ban 剧本：单步、danger 与任务书一致、参数齐。
    ///
    /// `fail2ban_enable` / `_disable` 共用 `f2b_apply`（由 `enabled` 区分），
    /// `_ban` / `_unban` 各自一个动作——封禁是危险操作，解封不是。
    /// 放行列表 `fail2ban_trusted` 单独见下面的契约测试。
    #[test]
    fn fail2ban_playbooks_match_the_matrix() {
        let cases: &[(&str, &str, bool, &[&str])] = &[
            (
                "fail2ban_enable",
                "f2b_apply",
                true,
                &["jail", "maxretry", "findtime", "bantime"],
            ),
            ("fail2ban_disable", "f2b_apply", true, &["jail"]),
            ("fail2ban_unban", "f2b_unban", false, &["jail", "ip"]),
            ("fail2ban_ban", "f2b_ban", true, &["jail", "ip"]),
        ];

        for (id, action, danger, params) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.danger, *danger, "{id} 的 danger");
            assert_eq!(pb.category, "安全", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(&pb.steps[0].action, action, "{id} 的动作");
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(&names, params, "{id} 的参数定义");
            let required = |name: &str| {
                pb.params
                    .iter()
                    .find(|p| p.name == name)
                    .unwrap_or_else(|| panic!("{id} 缺参数 {name}"))
                    .required
            };
            assert!(required("jail"), "{id} 的 jail 必须必填");
            if params.contains(&"ip") {
                assert!(required("ip"), "{id} 的 ip 必须必填");
            }
        }

        // apply 的开关写死在剧本里，调用方只能改阈值，不能顺手把方向改掉
        assert_eq!(
            get("fail2ban_enable").unwrap().steps[0].args["enabled"],
            "true"
        );
        assert_eq!(
            get("fail2ban_disable").unwrap().steps[0].args["enabled"],
            "false"
        );
        assert_eq!(
            get("fail2ban_ban").unwrap().steps[0].args["jail"],
            "{{ params.jail }}"
        );

        // data_dir 必须从 zaobot.* 注入，不能再硬编码 /var/lib/zaobot。
        for id in ["fail2ban_enable", "fail2ban_disable"] {
            assert_eq!(
                get(id).unwrap().steps[0].args["data_dir"],
                "{{ zaobot.data_dir }}",
                "{id} 必须把 zaobot.data_dir 传给 f2b_apply"
            );
        }
    }

    /// 放行列表剧本：非 danger、显式 reauth、单步、ips 可留空（清空列表）、
    /// data_dir 走引擎注入；没有任何口令/密钥参数。
    #[test]
    fn fail2ban_trusted_playbook_matches_the_contract() {
        let pb = get("fail2ban_trusted").expect("缺内置剧本 fail2ban_trusted");
        assert_eq!(pb.category, "安全");
        assert!(!pb.danger, "放行列表只要求当前密码，不是危险确认");
        assert!(pb.reauth, "YAML 必须显式 reauth: true");
        assert!(
            pb.requires_reauth(),
            "动作 fail2ban_trusted_ips ∈ ACTION_REAUTH"
        );
        assert_eq!(pb.steps.len(), 1, "应是单步剧本");
        let step = &pb.steps[0];
        assert_eq!(step.action, "fail2ban_trusted_ips");
        assert_eq!(step.args["ips"], "{{ params.ips }}");
        assert_eq!(step.args["data_dir"], "{{ zaobot.data_dir }}");

        let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["ips"], "只声明 ips 一个参数");
        let ips = &pb.params[0];
        assert!(!ips.required, "ips 必须可留空：空列表表示清空");
        assert!(!ips.is_sensitive(), "放行 IP 不是敏感参数");
        assert!(!pb.has_secret_params(), "放行列表不该有口令/密钥参数");
    }

    /// WAF 两个剧本：七步 / 中性关闭、danger=false、失败能回滚。
    #[test]
    fn waf_playbooks_match_the_matrix() {
        let apply = get("waf_apply").unwrap();
        assert!(!apply.danger, "应用规则不该按危险剧本二次确认");
        assert_eq!(apply.requires.adopted.as_deref(), Some("nginx"));
        let ids: Vec<&str> = apply.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "ensure_dir",
                "write_http",
                "write_server",
                "write_ip",
                "hook",
                "test",
                "reload"
            ],
            "七步顺序变了要重新想一遍回滚语义"
        );
        assert_eq!(apply.steps[1].action, "file_write");
        assert_eq!(
            apply.steps[1].rollback.as_ref().unwrap().action,
            "file_restore"
        );
        assert_eq!(apply.steps[4].action, "include_ensure");
        let rb = apply.steps[4].rollback.as_ref().unwrap();
        assert_eq!(rb.action, "include_remove");
        assert_eq!(
            rb.args.get("only_if").map(String::as_str),
            Some("{{ steps.hook.changed }}"),
            "没追加就不能删：rollback 必须看 changed"
        );
        assert_eq!(apply.steps[5].action, "nginx_test");
        assert_eq!(apply.steps[6].action, "nginx_reload");
        assert_eq!(
            apply.steps[6].args.get("unit").map(String::as_str),
            Some("{{ params.nginx_unit }}")
        );

        let disable = get("waf_disable").unwrap();
        assert!(!disable.danger);
        assert_eq!(disable.requires.adopted.as_deref(), Some("nginx"));
        assert!(
            !disable
                .steps
                .iter()
                .any(|s| s.action == "include_remove" || s.action == "unlink"),
            "关闭不该移除 include 行"
        );
        let http = disable.steps.iter().find(|s| s.id == "write_http").unwrap();
        assert!(
            http.args["content"].contains("WAF 已关闭"),
            "{}",
            http.args["content"]
        );
        assert!(
            http.args["content"].contains("ip-lists.conf"),
            "关闭后仍要 include IP 名单：{}",
            http.args["content"]
        );
        let server = disable
            .steps
            .iter()
            .find(|s| s.id == "write_server")
            .unwrap();
        assert!(
            server.args["content"].contains("WAF 已关闭"),
            "{}",
            server.args["content"]
        );
    }

    /// 新站点配置必须含 WAF include。旧站点不被改动——那是覆盖扫描接口的事。
    #[test]
    fn site_create_includes_the_waf_server_conf() {
        let pb = get("site_create").unwrap();
        let write = pb.steps.iter().find(|s| s.id == "write_conf").unwrap();
        assert_eq!(
            write.action, "site_write",
            "建站已改为调用 site_write 生成配置，不再在 YAML 里写死模板"
        );
        assert_eq!(
            write.args.get("waf_include").map(String::as_str),
            Some("{{ zaobot.data_dir }}/waf/server.conf"),
            "WAF include 必须传给生成器，否则保存一次站点就失去防护"
        );
        assert_eq!(
            write.args.get("mode").map(String::as_str),
            Some("create"),
            "site_create 是创建语义：同名已存在应当拒绝"
        );
    }

    /// `site_apply`：同名覆盖，步骤固定；WAF include 同样必须传。
    #[test]
    fn site_apply_overwrites_and_keeps_the_waf_include() {
        let pb = get("site_apply").expect("缺内置剧本 site_apply");
        assert!(!pb.danger, "保存站点不该按危险剧本二次确认");
        assert_eq!(pb.requires.adopted.as_deref(), Some("nginx"));
        let ids: Vec<&str> = pb.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "prepare_logs",
                "write_conf",
                "enable",
                "test",
                "reload",
                "verify"
            ],
            "顺序变了要重新想一遍回滚语义"
        );
        let write = pb.steps.iter().find(|s| s.id == "write_conf").unwrap();
        assert_eq!(write.action, "site_write");
        assert_eq!(write.args.get("mode").map(String::as_str), Some("apply"));
        assert_eq!(
            write.args.get("spec").map(String::as_str),
            Some("{{ params.spec }}")
        );
        assert_eq!(
            write.args.get("waf_include").map(String::as_str),
            Some("{{ zaobot.data_dir }}/waf/server.conf")
        );
        // 覆盖场景刻意不回滚文件（备份留在磁盘上，报告给出路径）。
        assert!(
            write.rollback.is_none(),
            "site_apply 的 write_conf 不该声明回滚"
        );
        // 校验必须在启用之后，reload 必须在 test 之后。
        let actions: Vec<&str> = pb.steps.iter().map(|s| s.action.as_str()).collect();
        let test_at = actions.iter().position(|a| *a == "nginx_test").unwrap();
        let symlink_at = actions.iter().position(|a| *a == "symlink").unwrap();
        let reload_at = actions.iter().position(|a| *a == "nginx_reload").unwrap();
        assert!(symlink_at < test_at && test_at < reload_at);
        // domain 参数是防串的复核条件，必须必填。
        let domain = pb.params.iter().find(|p| p.name == "domain").unwrap();
        assert!(domain.required);
    }

    /// M14-02 的两个 compose 剧本：结构、danger 标记、路径来自 zaobot.*。
    #[test]
    fn compose_playbooks_match_the_matrix() {
        let apply = get("compose_apply").unwrap();
        assert!(!apply.danger, "部署不删数据，不该按危险剧本二次确认");
        assert_eq!(apply.category, "容器");
        let names: Vec<&str> = apply.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["project", "file_content", "env_content"]);
        assert!(
            apply
                .params
                .iter()
                .filter(|p| p.name != "env_content")
                .all(|p| p.required)
        );
        assert!(
            !apply
                .params
                .iter()
                .find(|p| p.name == "env_content")
                .unwrap()
                .required,
            "env_content 是可选参数：留空 = 不写 .env"
        );
        assert!(
            apply
                .params
                .iter()
                .find(|p| p.name == "env_content")
                .unwrap()
                .sensitive,
            ".env 内容必须是 sensitive 参数"
        );
        let actions: Vec<&str> = apply.steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(
            actions,
            vec![
                "compose_check",
                "compose_owned",
                "mkdir_p",
                "file_write",
                "env_write",
                "compose_pull",
                "compose_up"
            ],
            "顺序变了要重新想一遍失败时会发生什么；compose_check 必须在写盘之前"
        );
        // C2b A 方案：内容检查是第一步，且只读（预演也会执行）。
        assert_eq!(apply.steps[0].id, "check_content");
        assert_eq!(
            apply.steps[0].args["project_root"],
            "{{ zaobot.compose_root }}/{{ params.project }}"
        );
        assert_eq!(apply.steps[0].args["compose"], "{{ params.file_content }}");
        assert_eq!(apply.steps[0].args["env"], "{{ params.env_content }}");
        assert!(!apply.requires_reauth(), "compose_apply 不进 35 清单");
        let check = apply.steps.iter().find(|s| s.id == "check_owned").unwrap();
        assert_eq!(check.args["project"], "{{ params.project }}");
        assert_eq!(
            check.args["file"],
            "{{ zaobot.compose_root }}/{{ params.project }}/compose.yaml"
        );

        // 没有 rollback：删掉刚写的文件不会撤销已经发生的 pull / up
        assert!(
            apply.steps.iter().all(|s| s.rollback.is_none()),
            "compose_apply 刻意不回滚（见 YAML 头注释）"
        );

        // 所有路径都由引擎注入的 zaobot.compose_root 拼出，前端不拼路径
        let write = apply.steps.iter().find(|s| s.id == "write_file").unwrap();
        assert_eq!(
            write.args["path"],
            "{{ zaobot.compose_root }}/{{ params.project }}/compose.yaml"
        );
        assert_eq!(write.args["mode"], "0644");
        assert_eq!(write.args["content"], "{{ params.file_content }}");
        for id in ["pull", "up"] {
            let step = apply.steps.iter().find(|s| s.id == id).unwrap();
            assert_eq!(
                step.args["file"], write.args["path"],
                "{id} 读的必须是刚写的文件"
            );
            assert_eq!(step.args["project"], "{{ params.project }}");
        }

        let down = get("compose_down").unwrap();
        assert!(down.danger, "down 会停服务，可能删卷");
        assert_eq!(down.category, "容器");
        assert_eq!(down.steps.len(), 1);
        assert_eq!(down.steps[0].action, "compose_down");
        let names: Vec<&str> = down.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["project", "remove_volumes"]);
        assert_eq!(
            down.steps[0].args["remove_volumes"],
            "{{ params.remove_volumes }}"
        );
        assert_eq!(
            down.steps[0].args["file"],
            "{{ zaobot.compose_root }}/{{ params.project }}/compose.yaml"
        );
    }

    /// M14-04b：容器页单独调用的两个单步剧本。
    ///
    /// 页面把接口拿到的 `file` 直接传进来，engine 在步骤执行前校验它落在
    /// `zaobot.compose_root` 之下、父目录名等于 `project`；所以剧本只声明两个
    /// 必填参数，路径不自己拼。单步、danger=false——up / pull 都不删数据。
    #[test]
    fn compose_single_step_playbooks_match_the_matrix() {
        let cases: &[(&str, &str)] = &[
            ("compose_up", "compose_up"),
            ("compose_pull", "compose_pull"),
        ];

        for (id, action) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "容器", "{id} 的分类");
            assert!(!pb.danger, "{id} 不删数据，不该按危险剧本二次确认");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(&pb.steps[0].action, action, "{id} 的动作");

            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, vec!["project", "file"], "{id} 的参数定义");
            assert!(
                pb.params.iter().all(|p| p.required),
                "{id} 的 project 与 file 都必须必填"
            );

            // 路径来自调用方：剧本只做透传，不拼 compose_root。拼路径会让
            // 「接口给的路径」和「实际执行的路径」成为两个真相来源。
            assert_eq!(pb.steps[0].args["project"], "{{ params.project }}");
            assert_eq!(pb.steps[0].args["file"], "{{ params.file }}");

            // 回滚一个已经发生的 docker up / pull 是不可能的。
            assert!(
                pb.steps[0].rollback.is_none(),
                "{id} 不该声明回滚：docker 的状态删不回来"
            );
        }
    }

    /// 宿主 Compose 三个剧本：全部 reauth（down 还 danger），单步，
    /// `allow_host: "true"` 固定写死，file 只能来自接口参数。
    #[test]
    fn compose_host_playbooks_are_reauth_and_pin_allow_host() {
        let cases: &[(&str, &str, bool, &[&str])] = &[
            ("compose_host_up", "compose_up", false, &["project", "file"]),
            (
                "compose_host_down",
                "compose_down",
                true,
                &["project", "file", "remove_volumes"],
            ),
            (
                "compose_host_pull",
                "compose_pull",
                false,
                &["project", "file"],
            ),
        ];

        for (id, action, danger, params) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.category, "容器", "{id} 的分类");
            assert_eq!(pb.danger, *danger, "{id} 的 danger");
            assert!(pb.reauth, "{id} 的 YAML 必须显式 reauth: true");
            assert!(pb.requires_reauth(), "{id} 必须要求再认证");
            assert!(
                pb.description.contains("原地")
                    && pb.description.contains("不移动")
                    && pb.description.contains("面板卸载不会停止"),
                "{id} 的描述必须说明原地操作与卸载不影响：{}",
                pb.description
            );
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            let step = &pb.steps[0];
            assert_eq!(step.action, *action, "{id} 的动作");
            assert_eq!(step.args["project"], "{{ params.project }}");
            assert_eq!(
                step.args["file"], "{{ params.file }}",
                "{id} 的 file 必须来自接口，不能自己拼 compose_root"
            );
            assert_eq!(
                step.args["allow_host"], "true",
                "{id} 必须固定 allow_host，用户不能通过参数关掉它"
            );
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(&names, params, "{id} 的参数定义");
            assert!(
                pb.params
                    .iter()
                    .find(|p| p.name == "project")
                    .unwrap()
                    .required
                    && pb
                        .params
                        .iter()
                        .find(|p| p.name == "file")
                        .unwrap()
                        .required,
                "{id} 的 project 与 file 必须必填"
            );
            if *id == "compose_host_down" {
                let volumes = pb
                    .params
                    .iter()
                    .find(|p| p.name == "remove_volumes")
                    .unwrap();
                assert_eq!(
                    volumes.kind,
                    crate::ParamKind::Bool,
                    "remove_volumes 是 bool"
                );
                assert_eq!(volumes.default.as_deref(), Some("false"));
                assert_eq!(
                    step.args["remove_volumes"], "{{ params.remove_volumes }}",
                    "down 的删卷必须显式传参"
                );
            } else {
                assert!(
                    !step.args.contains_key("remove_volumes"),
                    "{id} 不该有删卷参数"
                );
            }
            assert!(step.rollback.is_none(), "{id} 不该声明回滚");
        }
    }

    /// 预演必须显示渲染后的完整命令行，且不调用 docker。
    ///
    /// 用 `/var/lib/...` 而不是临时目录：这里验的是预演（只做字形校验），
    /// 不碰盘；跨平台跑也成立。
    #[tokio::test]
    async fn compose_single_step_preview_shows_the_full_command_line() {
        use crate::{Engine, RunStatus};
        use std::collections::BTreeMap;
        use std::sync::Arc;
        use zaobot_tools::{CommandRunner, MockRunner};

        let root = "/var/lib/zaobot/compose";
        let file = format!("{root}/myapp/compose.yaml");
        let cases = [
            ("compose_up", "up -d", "将启动项目 myapp"),
            ("compose_pull", "pull", "将拉取项目 myapp 的镜像"),
        ];

        for (id, tail, text) in cases {
            let mock = Arc::new(MockRunner::new());
            let runner: Arc<dyn CommandRunner> = mock.clone();
            let e = Engine::new(runner);
            e.set_zaobot_value("compose_root", root);

            let params = BTreeMap::from([
                ("project".to_string(), "myapp".to_string()),
                ("file".to_string(), file.clone()),
            ]);
            let r = e.run(&get(id).unwrap(), params, true).await.unwrap();

            assert_eq!(r.status, RunStatus::DryRun, "{id}: {:?}", r.steps);
            assert_eq!(
                r.steps[0].plan[0],
                format!("docker compose -f {file} -p myapp {tail}"),
                "{id} 预演必须显示渲染后的完整命令行"
            );
            assert!(r.steps[0].text.contains(text), "{id}: {}", r.steps[0].text);
            // 预演可以只读查询（同名外部项目守卫），但绝不能改动 docker。
            let mutating: Vec<String> = mock
                .calls()
                .into_iter()
                .filter(|call| !call.starts_with("docker ps "))
                .collect();
            assert!(
                mutating.is_empty(),
                "{id} 预演不该改动 docker：{mutating:?}"
            );
            if id == "compose_up" {
                assert!(
                    mock.calls()
                        .iter()
                        .any(|call| call.starts_with("docker ps ")),
                    "compose_up 预演必须先查同名外部项目"
                );
            }
        }
    }

    /// M14-03 的七个容器剧本：单步、动作与参数齐、danger 与任务书一致。
    ///
    /// 参数名是给人看的（`name` / `volume` / `network`），动作层的键
    /// （`container`）在 args 里映射；改映射会让动作当场报缺参。
    #[test]
    fn container_playbooks_match_the_matrix() {
        let cases: &[(&str, &str, bool, &[&str])] = &[
            ("container_ctl", "docker_ctl", false, &["name", "verb"]),
            (
                "container_remove",
                "docker_remove",
                true,
                &["name", "force"],
            ),
            ("image_pull", "docker_pull", false, &["image"]),
            ("image_remove", "image_remove", true, &["image", "force"]),
            ("volume_remove", "volume_remove", true, &["volume"]),
            ("network_remove", "network_remove", true, &["network"]),
            ("docker_cleanup", "docker_prune", true, &["scope"]),
        ];

        for (id, action, danger, params) in cases {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.danger, *danger, "{id} 的 danger");
            assert_eq!(pb.category, "容器", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(&pb.steps[0].action, action, "{id} 的动作");
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(&names, params, "{id} 的参数定义");
        }

        // 给人看的 name / volume / network 必须映射到动作的键。
        assert_eq!(
            get("container_ctl").unwrap().steps[0].args["container"],
            "{{ params.name }}"
        );
        assert_eq!(
            get("container_remove").unwrap().steps[0].args["container"],
            "{{ params.name }}"
        );
        assert_eq!(
            get("volume_remove").unwrap().steps[0].args["volume"],
            "{{ params.volume }}"
        );
        assert_eq!(
            get("network_remove").unwrap().steps[0].args["network"],
            "{{ params.network }}"
        );

        // 清理范围由前端参数对话框展示：help 必须列出全部五个 scope，
        // 并写明 unused_volumes 的删除不可恢复。
        let cleanup = get("docker_cleanup").unwrap();
        let scope_help = cleanup
            .params
            .iter()
            .find(|p| p.name == "scope")
            .map(|p| p.help.as_str())
            .unwrap_or("");
        for scope in [
            "dangling_images",
            "stopped_containers",
            "unused_networks",
            "build_cache",
            "unused_volumes",
        ] {
            assert!(
                scope_help.contains(scope),
                "docker_cleanup 的 help 缺 `{scope}`：{scope_help}"
            );
        }
        assert!(
            scope_help.contains("不可恢复"),
            "docker_cleanup 的 help 要写明删卷不可恢复：{scope_help}"
        );

        // 只有启停与拉镜像是非危险：其余五个都会删东西。
        let books = load().unwrap();
        let danger_ids: Vec<&str> = books
            .iter()
            .filter(|p| p.category == "容器" && p.danger)
            .map(|p| p.id.as_str())
            .collect();
        for id in [
            "container_remove",
            "container_stop_remove",
            "image_remove",
            "volume_remove",
            "network_remove",
            "docker_cleanup",
        ] {
            assert!(danger_ids.contains(&id), "{id} 必须是 danger");
        }
        for id in ["container_ctl", "image_pull"] {
            assert!(!danger_ids.contains(&id), "{id} 不该是 danger");
        }
    }

    /// 「停止并删除」= 先优雅停止再删，固定 force=false。
    ///
    /// 不用 `rm -f`：强制终止对数据库类容器有损坏数据的风险；停止失败时
    /// 整次失败、不删除，报告的 error 是 docker 的 stderr。
    #[test]
    fn container_stop_remove_stops_before_removing_without_force() {
        let pb = get("container_stop_remove").expect("缺内置剧本 container_stop_remove");
        assert!(pb.danger);
        assert_eq!(pb.category, "容器");
        let params: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(params, vec!["name"]);
        assert_eq!(pb.steps.len(), 2);

        assert_eq!(pb.steps[0].id, "stop");
        assert_eq!(pb.steps[0].action, "docker_ctl");
        assert_eq!(pb.steps[0].args["container"], "{{ params.name }}");
        assert_eq!(pb.steps[0].args["verb"], "stop");

        assert_eq!(pb.steps[1].id, "remove");
        assert_eq!(pb.steps[1].action, "docker_remove");
        assert_eq!(pb.steps[1].args["container"], "{{ params.name }}");
        assert_eq!(pb.steps[1].args["force"], "false");
        assert!(
            !pb.steps.iter().any(|step| {
                step.args.values().any(|value| value.contains("-f"))
                    || step.args.values().any(|value| value == "true")
            }),
            "不能出现 rm -f 或 force=true"
        );
    }

    /// 应用商店两个剧本（B-05）：单步、category=应用、data_dir 来自 zaobot.*。
    ///
    /// `params` 必须 sensitive：它里面是各应用参数（可能有口令），
    /// 而剧本审计与报告只按参数名清洗，不解析 JSON 内部。
    #[test]
    fn app_playbooks_match_the_matrix() {
        let deploy = get("app_deploy").expect("缺内置剧本 app_deploy");
        assert!(!deploy.danger, "部署不删数据，不该按危险剧本二次确认");
        assert_eq!(deploy.category, "应用");
        assert_eq!(deploy.steps.len(), 1);
        assert_eq!(deploy.steps[0].action, "app_deploy");
        let names: Vec<&str> = deploy.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["app", "instance", "params", "mode", "image_mirror"]
        );
        assert!(
            deploy
                .params
                .iter()
                .find(|p| p.name == "params")
                .unwrap()
                .sensitive,
            "params JSON 里可能有口令，必须 sensitive"
        );
        let mirror = deploy
            .params
            .iter()
            .find(|p| p.name == "image_mirror")
            .unwrap();
        assert!(!mirror.required, "镜像加速是可选项");
        assert_eq!(mirror.default.as_deref(), Some(""), "缺省用官方源");
        assert_eq!(deploy.steps[0].args["data_dir"], "{{ zaobot.data_dir }}");
        assert_eq!(deploy.steps[0].args["app"], "{{ params.app }}");
        assert_eq!(deploy.steps[0].args["mode"], "{{ params.mode }}");
        assert_eq!(
            deploy.steps[0].args["image_mirror"],
            "{{ params.image_mirror }}"
        );
        assert!(
            deploy.steps[0].rollback.is_none(),
            "应用部署的回滚在动作内部"
        );

        let destroy = get("app_destroy").expect("缺内置剧本 app_destroy");
        assert!(destroy.danger, "purge=true 会删数据");
        assert_eq!(destroy.category, "应用");
        assert_eq!(destroy.steps.len(), 1);
        assert_eq!(destroy.steps[0].action, "app_destroy");
        let names: Vec<&str> = destroy.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["app", "instance", "purge"]);
        assert_eq!(destroy.steps[0].args["purge"], "{{ params.purge }}");
        assert_eq!(destroy.steps[0].args["data_dir"], "{{ zaobot.data_dir }}");
        assert_eq!(
            destroy
                .params
                .iter()
                .find(|p| p.name == "purge")
                .unwrap()
                .default
                .as_deref(),
            Some("false"),
            "默认必须是「保留数据」"
        );

        // B-07/B-08：启停与更新是单步、非危险、不写文件（没有 rollback），
        // 参数只有 app/instance。更新必须复用实例文件，不能重新渲染。
        for (id, action, step_id) in [
            ("app_start", "app_start", "start"),
            ("app_stop", "app_stop", "stop"),
            ("app_update", "app_update", "update"),
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(!pb.danger, "{id} 不删数据，不该按危险剧本二次确认");
            assert_eq!(pb.category, "应用", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(pb.steps[0].id, step_id, "{id} 的步骤 id");
            assert_eq!(pb.steps[0].action, action, "{id} 的动作");
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, vec!["app", "instance"], "{id} 的参数定义");
            assert_eq!(pb.steps[0].args["app"], "{{ params.app }}");
            assert_eq!(pb.steps[0].args["instance"], "{{ params.instance }}");
            assert_eq!(
                pb.steps[0].args["data_dir"], "{{ zaobot.data_dir }}",
                "{id} 必须用引擎注入的数据目录"
            );
            assert!(
                pb.steps[0].rollback.is_none(),
                "{id} 不改文件：失败只报告，不回滚"
            );
        }
        assert_eq!(
            get("app_update").unwrap().steps[0].timeout_secs,
            900,
            "更新要覆盖 pull + up + 健康检查"
        );
    }

    /// B-06a 四个运行时剧本：单步、danger、category=运行时，runtime 写死，
    /// node 的 version 有默认值。
    ///
    /// `runtime` 不声明成参数：每个剧本对应一个固定运行时，用户不该通过
    /// 改参数把 runtime_php 跑成 Docker。`data_dir` 由引擎注入 `zaobot.data_dir`。
    #[test]
    fn runtime_playbooks_match_the_matrix() {
        for (id, runtime, params, timeout) in [
            ("runtime_docker", "docker", &[] as &[&str], 900),
            ("runtime_php", "php", &["version", "repo_consent"], 3600),
            ("runtime_node", "node", &["version"], 900),
            ("runtime_nginx", "nginx", &[] as &[&str], 900),
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.danger, "{id} 会改系统包集合/新增文件，必须 danger");
            assert_eq!(pb.category, "运行时", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(pb.steps[0].action, "runtime_install", "{id} 的动作");
            assert_eq!(pb.steps[0].args["runtime"], runtime, "{id} 的 runtime");
            assert_eq!(
                pb.steps[0].args["data_dir"], "{{ zaobot.data_dir }}",
                "{id} 必须用引擎注入的数据目录"
            );
            assert_eq!(
                pb.steps[0].timeout_secs, timeout,
                "{id} 的安装超时（PHP 多版本要把内层 apt 预算包住）"
            );
            assert!(
                pb.steps[0].rollback.is_none(),
                "{id} 不回滚：ADR-021 只装不删，失败即停并报告已完成步骤"
            );
            let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, params, "{id} 的参数定义");
        }

        let node = get("runtime_node").unwrap();
        let version = node.params.iter().find(|p| p.name == "version").unwrap();
        assert!(version.required, "Node 版本必须显式提供");
        assert_eq!(
            version.default.as_deref(),
            Some("22.11.0"),
            "默认用固定清单里的最新版本"
        );
        assert_eq!(
            node.steps[0].args["version"], "{{ params.version }}",
            "剧本只透传版本，固定清单校验在动作层"
        );
        let php = get("runtime_php").unwrap();
        let version = php.params.iter().find(|p| p.name == "version").unwrap();
        assert!(!version.required, "PHP 留空版本 = 发行版单版本");
        assert!(version.default.as_deref().unwrap_or("").is_empty());
        assert_eq!(
            php.steps[0].args["version"], "{{ params.version }}",
            "剧本只透传版本，固定清单校验在动作层"
        );
        let consent = php
            .params
            .iter()
            .find(|p| p.name == "repo_consent")
            .unwrap();
        assert!(!consent.required);
        assert_eq!(consent.default.as_deref(), Some("false"));
        assert_eq!(
            php.steps[0].args["repo_consent"],
            "{{ params.repo_consent }}"
        );
        for id in ["runtime_docker", "runtime_nginx"] {
            assert!(
                !get(id).unwrap().params.iter().any(|p| p.name == "version"),
                "{id} 不接受 version：版本由发行版仓库或固定清单决定"
            );
        }
    }

    /// ADR-043：PHP 扩展管理是单步 danger + reauth 剧本，参数与动作读取的
    /// 键一一对应；op 是封闭 choice，remove 的逐字确认由动作层校验。
    #[test]
    fn php_extension_playbook_matches_the_contract() {
        let pb = get("php_extension").expect("缺内置剧本 php_extension");
        assert_eq!(pb.category, "运行时");
        assert!(pb.danger, "扩展管理会改系统包集合/启用状态，必须 danger");
        assert!(pb.reauth, "YAML 必须显式 reauth: true");
        assert!(pb.requires_reauth(), "php_extension ∈ ACTION_REAUTH");

        let names: Vec<&str> = pb.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["op", "version", "extension", "confirm"]);
        let op = pb.params.iter().find(|p| p.name == "op").unwrap();
        assert_eq!(op.kind, crate::ParamKind::Choice);
        assert_eq!(op.options, vec!["install", "enable", "disable", "remove"]);
        assert!(op.required);
        assert_eq!(op.default.as_deref(), Some("install"));
        for name in ["version", "extension"] {
            let p = pb.params.iter().find(|p| p.name == name).unwrap();
            assert!(p.required, "{name} 必填");
        }
        let confirm = pb.params.iter().find(|p| p.name == "confirm").unwrap();
        assert!(!confirm.required, "confirm 只对 remove 必需，由动作层检查");

        assert_eq!(pb.steps.len(), 1);
        let step = &pb.steps[0];
        assert_eq!(step.action, "php_extension");
        for key in ["op", "version", "extension", "confirm"] {
            assert_eq!(
                step.args[key],
                format!("{{{{ params.{key} }}}}"),
                "必须透传 {key}"
            );
        }
        assert_eq!(step.timeout_secs, 1200);
        assert!(
            step.rollback.is_none(),
            "不回滚包管理器；报告已完成步骤与警告"
        );
    }

    /// PHP 多版本必须能被前端读到：Debian codename 匹配时给出固定版本和
    /// 公钥指纹；不在 SURY 覆盖范围时明确降级为单版本。
    #[test]
    fn php_installable_declares_multi_version_on_supported_debian() {
        let os = crate::runtimes::OsRelease::parse(
            "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\nPRETTY_NAME=\"Debian 12\"\n",
        );
        let info = crate::runtimes::installable(&os, crate::runtimes::Runtime::Php);
        let multi = info.multi_version.expect("PHP 必须带多版本说明");
        assert!(multi.supported);
        assert!(multi.note.contains(crate::runtimes::SURY_KEY_FINGERPRINT));
        assert_eq!(
            info.versions,
            crate::runtimes::PHP_MULTI_VERSIONS
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
        );

        let old = crate::runtimes::OsRelease::parse(
            "ID=debian\nVERSION_ID=\"11\"\nPRETTY_NAME=\"Debian 11\"\n",
        );
        let info = crate::runtimes::installable(&old, crate::runtimes::Runtime::Php);
        assert!(!info.multi_version.expect("PHP 必须带多版本说明").supported);
    }

    /// M16-06 的两个剧本：备份单步；恢复必须是「解压 → test → reload → 断言」，
    /// 且刻意没有回滚（失败不自动还原，报告给 pre-restore 路径）。
    #[test]
    fn site_backup_and_restore_playbooks_match_the_matrix() {
        let backup = get("site_backup").expect("缺内置剧本 site_backup");
        assert_eq!(backup.category, "备份");
        assert_eq!(backup.requires.adopted.as_deref(), Some("nginx"));
        let names: Vec<&str> = backup.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["domain", "site_root", "backup_dir"]);
        assert!(backup.params.iter().all(|p| p.required));
        assert_eq!(backup.steps.len(), 1);
        assert_eq!(backup.steps[0].action, "site_backup");
        assert_eq!(backup.steps[0].args["domain"], "{{ params.domain }}");
        assert_eq!(backup.steps[0].args["site_root"], "{{ params.site_root }}");
        assert_eq!(
            backup.steps[0].args["backup_dir"],
            "{{ params.backup_dir }}"
        );
        assert!(
            backup.steps[0].rollback.is_none(),
            "备份不写盘态，不需要回滚"
        );

        let restore = get("site_restore").expect("缺内置剧本 site_restore");
        assert_eq!(restore.category, "站点");
        assert_eq!(restore.requires.adopted.as_deref(), Some("nginx"));
        let ids: Vec<&str> = restore.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["restore", "test", "reload", "verify"]);
        assert_eq!(restore.steps[0].action, "site_restore");
        assert_eq!(
            restore.steps[0].args["archive"],
            "{{ params.backup_dir }}/{{ params.file }}"
        );
        assert_eq!(restore.steps[0].args["data_dir"], "{{ zaobot.data_dir }}");
        // 恢复覆盖已发生，自动回滚会再改一次盘面；安全网是 pre-restore 文件。
        assert!(
            restore.steps[0].rollback.is_none(),
            "site_restore 刻意不声明回滚，失败靠 pre-restore 备份人工恢复"
        );
        assert_eq!(restore.steps[1].action, "nginx_test");
        assert_eq!(restore.steps[2].action, "nginx_reload");
        assert_eq!(restore.steps[2].args["unit"], "{{ params.nginx_unit }}");
        assert_eq!(restore.steps[3].action, "require_path");
        assert_eq!(restore.steps[3].args["expect"], "file");
        assert_eq!(restore.steps[3].args["origin"], "output");
        assert!(
            restore.steps[3].args["path"].contains("/sites-available/"),
            "断言必须指向恢复出来的配置：{:?}",
            restore.steps[3].args["path"]
        );
    }

    // ---------------- M17-02：九个数据库剧本 ----------------

    #[test]
    fn db_playbooks_carry_the_expected_danger_and_secret_marks() {
        let expected: [(&str, bool, bool); 9] = [
            ("db_create", false, false),
            ("db_drop", true, false),
            ("db_user_create", false, true),
            ("db_user_password", false, true),
            ("db_user_drop", true, false),
            ("db_grant", true, false),
            ("db_revoke", false, false),
            ("db_dump", false, false),
            ("db_restore", true, false),
        ];
        for (id, danger, secret) in expected {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert_eq!(pb.danger, danger, "{id} 的 danger 标记不对");
            assert_eq!(pb.has_secret_params(), secret, "{id} 的口令参数标记不对");
            assert_eq!(pb.category, "数据库", "{id} 的分类");
            assert_eq!(pb.steps.len(), 1, "{id} 应是单步剧本");
            assert_eq!(pb.steps[0].action, id, "{id} 的步骤动作");
            assert!(
                pb.steps[0].rollback.is_none(),
                "数据库动作不自动回滚（删库/删用户不可逆，恢复靠备份）"
            );

            let engine = pb.params.iter().find(|p| p.name == "engine").unwrap();
            assert_eq!(engine.kind, crate::ParamKind::Choice);
            assert_eq!(
                engine.options,
                vec!["mysql".to_string(), "postgres".to_string()]
            );
            assert_eq!(engine.default.as_deref(), Some("mysql"));
        }

        for id in ["db_user_create", "db_user_password"] {
            let pb = get(id).unwrap();
            let password = pb.params.iter().find(|p| p.name == "password").unwrap();
            assert_eq!(password.kind, crate::ParamKind::Secret);
            assert!(password.required, "{id} 的口令必填");
            assert!(
                pb.sensitive_names().contains(&"password"),
                "{id} 的口令必须算敏感参数"
            );
        }

        let grant = get("db_grant").unwrap();
        assert!(
            grant
                .params
                .iter()
                .any(|p| p.name == "privileges" && p.default.as_deref() == Some("all"))
        );
        for id in ["db_dump", "db_restore"] {
            let pb = get(id).unwrap();
            // M17-04：目录由 server 注入（<data_dir>/backups/db），剧本不再声明。
            assert!(
                pb.params.iter().all(|p| p.name != "backup_dir"),
                "{id} 不能声明 backup_dir"
            );
            assert!(
                pb.params
                    .iter()
                    .any(|p| p.name == "dump_file" && p.required),
                "{id} 的 dump_file 必填"
            );
        }
    }

    /// M17-06b：`db_restore` 的 `clean` 参数必须真的进 step args，
    /// 否则动作读不到、`clean:true` 静默失效。
    #[test]
    fn db_restore_passes_clean_and_backup_help_uses_sql_suffixes() {
        let restore = get("db_restore").unwrap();
        let clean = restore
            .params
            .iter()
            .find(|p| p.name == "clean")
            .expect("db_restore 声明 clean 参数");
        assert_eq!(clean.kind, crate::ParamKind::Bool);
        assert_eq!(clean.default.as_deref(), Some("false"));
        // M17-06d：pg_restore --clean 只替换备份归档里的对象，不能写成「清空库」。
        assert!(
            clean.label.contains("替换"),
            "clean 的 label 应说「替换」而非「删除」：{}",
            clean.label
        );
        assert!(
            clean.help.contains("不会清空目标库") && clean.help.contains("不会删除备份之外的表"),
            "clean 的 help 要讲清 pg_restore 的归档对象语义：{}",
            clean.help
        );
        assert_eq!(
            restore.steps[0].args.get("clean").map(String::as_str),
            Some("{{ params.clean }}"),
            "clean 必须透传到动作 args"
        );
        assert_eq!(
            restore.steps[0].args.get("dump_file").map(String::as_str),
            Some("{{ params.dump_file }}")
        );

        for (id, placeholder) in [
            ("db_dump", "mydb-20261123.sql"),
            ("db_restore", "mydb-20261123.sql"),
        ] {
            let pb = get(id).unwrap();
            let dump_file = pb.params.iter().find(|p| p.name == "dump_file").unwrap();
            assert_eq!(
                dump_file.placeholder, placeholder,
                "{id} 的备份名示例应是 .sql"
            );
            assert!(
                dump_file.help.contains(".sql") && dump_file.help.contains(".dump"),
                "{id} 的 help 要写清 MySQL 用 .sql、PostgreSQL 用 .dump：{}",
                dump_file.help
            );
        }
        let restore_file = restore
            .params
            .iter()
            .find(|p| p.name == "dump_file")
            .unwrap();
        assert!(
            restore_file.help.contains("未压缩"),
            "MySQL 备份未压缩要说清楚：{}",
            restore_file.help
        );
    }

    /// 五个带 `host` 参数的数据库剧本必须把 IPv6 回环 `::1` 列进 options
    /// （M17-04b）。`GrantHost::parse` 已接受 `::1`，剧本不列前端就少一个选项；
    /// help 要写明它是 IPv6 回环，否则和 `loopback`（IPv4）分不清。
    #[test]
    fn db_user_host_options_include_ipv6_loopback() {
        for id in [
            "db_user_create",
            "db_user_password",
            "db_user_drop",
            "db_grant",
            "db_revoke",
        ] {
            let pb = get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            let host = pb
                .params
                .iter()
                .find(|p| p.name == "host")
                .unwrap_or_else(|| panic!("{id} 缺 host 参数"));
            assert_eq!(
                host.kind,
                crate::ParamKind::Choice,
                "{id} 的 host 是 choice"
            );
            let options: Vec<&str> = host.options.iter().map(String::as_str).collect();
            assert_eq!(
                options,
                vec!["localhost", "loopback", "::1", "any"],
                "{id} 的 host options 必须含 IPv6 回环 ::1"
            );
            assert_eq!(host.default.as_deref(), Some("localhost"), "{id}");
            assert!(
                host.help.contains("IPv6"),
                "{id} 的 host help 要点明 IPv6 回环：{}",
                host.help
            );
        }
    }

    // ---------------- C2b A 方案：compose_apply 写盘前内容检查 ----------------

    use std::collections::BTreeMap;
    use std::sync::Arc;
    use zaobot_tools::{CommandRunner, MockRunner};

    fn compose_engine(root: &str) -> (crate::Engine, Arc<MockRunner>) {
        let mock = Arc::new(MockRunner::new());
        let dyn_runner: Arc<dyn CommandRunner> = mock.clone();
        let e = crate::Engine::new(dyn_runner);
        e.set_ownership(crate::Ownership::permissive());
        e.set_zaobot_value("data_dir", root);
        e.set_zaobot_value("compose_root", format!("{root}/compose"));
        (e, mock)
    }

    fn compose_params(project: &str, yaml: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("project".to_string(), project.to_string()),
            ("file_content".to_string(), yaml.to_string()),
            ("env_content".to_string(), String::new()),
        ])
    }

    #[tokio::test]
    async fn compose_check_runs_in_dry_run_and_blocks_before_mkdir() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data = std::env::temp_dir().join(format!("zaobot-c2b-compose-{nonce}"));
        let root = data.to_string_lossy().to_string();
        let pb = get("compose_apply").unwrap();

        let cases = [
            "services:\n  app:\n    image: nginx:1.27\n    privileged: true\n",
            "services:\n  app:\n    image: nginx:1.27\n    network_mode: host\n",
            "services:\n  app:\n    image: nginx:1.27\n    cap_add: [SYS_ADMIN]\n",
            "services:\n  app:\n    image: nginx:1.27\n    volumes:\n      - /etc:/host-etc\n",
            "services:\n  app:\n    image: nginx:1.27\n    volumes_from: [other]\n",
            "services:\n  app:\n    image: nginx:1.27\n    volumes:\n      - ${PRIV}:/data\n",
        ];
        for (i, yaml) in cases.iter().enumerate() {
            let project = format!("evil{i}");
            let (e, mock) = compose_engine(&root);
            let r = e
                .run(&pb, compose_params(&project, yaml), true)
                .await
                .unwrap();
            assert_eq!(
                r.status,
                crate::RunStatus::Failed,
                "case {i}: {:?}",
                r.steps
            );
            assert_eq!(r.steps[0].id, "check_content", "case {i}");
            assert_eq!(r.steps[0].status, "failed", "case {i}");
            assert!(
                !data.join("compose").join(&project).exists(),
                "case {i} 失败时不能创建项目目录"
            );
            assert!(
                mock.calls()
                    .iter()
                    .all(|c| !c.starts_with("docker compose")),
                "case {i} 不能跑 docker compose：{:?}",
                mock.calls()
            );
        }

        // 正常 compose：预演也通过（只读检查），仍不建目录、不跑 docker。
        let (e, mock) = compose_engine(&root);
        let r = e
            .run(
                &pb,
                compose_params(
                    "good",
                    "services:\n  app:\n    image: nginx:1.27\n    volumes:\n      - ./data:/data\n",
                ),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::RunStatus::DryRun, "{:?}", r.steps);
        assert_eq!(r.steps[0].id, "check_content");
        assert_eq!(r.steps[0].status, "ok");
        assert!(!data.join("compose").join("good").exists());
        assert!(
            mock.calls()
                .iter()
                .all(|c| !c.starts_with("docker compose")),
            "{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn compose_check_missing_compose_root_fails_explicitly() {
        let mock = Arc::new(MockRunner::new());
        let dyn_runner: Arc<dyn CommandRunner> = mock;
        let e = crate::Engine::new(dyn_runner);
        e.set_ownership(crate::Ownership::permissive());
        e.set_zaobot_value("data_dir", "/var/lib/zaobot");
        let pb = get("compose_apply").unwrap();
        let r = e
            .run(
                &pb,
                compose_params("x", "services:\n  app:\n    image: nginx:1.27\n"),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::RunStatus::Failed);
        let text = serde_json::to_string(&r.steps).unwrap();
        assert!(text.contains("compose 根"), "{text}");
    }
}
