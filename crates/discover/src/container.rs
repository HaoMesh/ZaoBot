//! Docker。
//!
//! 容器与「配置文件」是两回事：启停容器不写任何文件，不碰 `/etc/docker`。
//! 所以这里是「宿主管理 + 允许操作」的组件——能启停容器、原地管理已有的
//! Compose 项目，但不会自动改写 daemon.json 或宿主 compose 文件；需要改
//! 配置时走文件页手动编辑（保存自动备份、再认证）。

use crate::probe::{find_binary, text, unit_info};
use crate::{Adopted, Component, Item, Managed};
use std::path::Path;
use std::sync::Arc;
use zaobot_tools::CommandRunner;

/// Docker 的自动化能力边界。
///
/// 运行时操作（启停容器、compose 启停）不是写文件；配置文件的修改留给
/// 文件页，面板只负责备份与再认证，不自动改写。
fn docker_capabilities() -> (Vec<String>, Vec<String>, Vec<String>) {
    (
        vec![
            "启停、重启已有容器（改的是运行时状态，不写配置文件）".into(),
            "读容器日志".into(),
            "查看镜像与状态".into(),
            "管理宿主已有的 Compose 项目（原地启停，不迁移文件）".into(),
            "daemon.json 可在文件页编辑（自动备份，需再认证）".into(),
        ],
        vec![
            "不会自动改写 daemon.json 或宿主 compose 文件；需要时在文件页手动编辑".into(),
            "删除数据卷".into(),
            "构建镜像".into(),
        ],
        vec![
            "启停容器是运行时操作，不写任何文件，所以不受写入边界限制；\
             但它会中断服务，走剧本执行时仍然要人点确认。"
                .into(),
            "容器与 Compose 操作是运行时操作，卸载 ZaoBot 不会停止容器或删除卷；\
             daemon.json 修改后需自行重启 docker。"
                .into(),
        ],
    )
}

pub async fn probe(runner: Arc<dyn CommandRunner>, _adopted: Arc<Adopted>) -> Component {
    let mut c = Component::absent("docker", "Docker");

    let Some(bin) = find_binary("docker") else {
        c.summary = "未安装 Docker".into();
        return c;
    };
    c.present = true;
    let bin_str = bin.to_string_lossy().to_string();
    c.binary = Some(bin_str.clone());

    let raw = text(&runner, &bin_str, &["--version"]).await;
    c.version = raw
        .trim()
        .strip_prefix("Docker version ")
        .map(|s| s.split(',').next().unwrap_or("").to_string())
        .or_else(|| Some(raw.trim().to_string()).filter(|s| !s.is_empty()));

    let unit = unit_info(&runner, "docker").await;
    if unit.exists {
        c.running = Some(unit.active);
    }
    let socket = ["/var/run/docker.sock", "/run/docker.sock"]
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| p.to_string());
    if socket.is_none() {
        c.notes
            .push("找不到 docker.sock。面板进程可能不在 docker 组，或 daemon 没起来。".into());
    }

    // 容器清单。用 | 分隔而不是 Go 模板的制表符：`--format` 里的 \t 是
    // 字面量，不会变成真正的 tab，切出来会带反斜杠。
    if c.running != Some(false) {
        let out = crate::probe::run(
            &runner,
            "docker",
            &["ps", "-a", "--format", "{{.Names}}|{{.Image}}|{{.Status}}"],
        )
        .await;

        match out {
            Some(o) if o.success() => {
                for line in o.stdout.lines() {
                    let mut it = line.splitn(3, '|');
                    let (Some(name), Some(image), status) =
                        (it.next(), it.next(), it.next().unwrap_or(""))
                    else {
                        continue;
                    };
                    if name.trim().is_empty() {
                        continue;
                    }
                    let running = status.starts_with("Up");
                    c.items.push(Item::new(
                        name.trim(),
                        format!("{} · {}", image.trim(), status.trim()),
                        if running { "running" } else { "stopped" },
                    ));
                }
            }
            Some(o) => {
                let err = crate::probe::first_line(&o.stderr);
                c.notes.push(format!("列容器失败：{err}"));
            }
            None => c.notes.push("docker 命令无法执行".into()),
        }
    }

    let running_n = c.items.iter().filter(|i| i.status == "running").count();
    c.managed = Managed::Host;
    c.summary = format!("宿主管理，{} 个容器（{running_n} 个在跑）", c.items.len());
    let (can, cannot, capability_notes) = docker_capabilities();
    c.can = can;
    c.cannot = cannot;
    c.notes.extend(capability_notes);
    c.config_paths = vec!["/etc/docker".into()];

    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_capabilities_are_tool_oriented() {
        let (can, cannot, notes) = docker_capabilities();
        assert!(
            can.iter().any(|s| s.contains("启停、重启已有容器")),
            "{can:?}"
        );
        assert!(
            can.iter()
                .any(|s| s.contains("Compose") && s.contains("不迁移文件")),
            "{can:?}"
        );
        assert!(
            can.iter()
                .any(|s| s.contains("daemon.json") && s.contains("文件页") && s.contains("再认证")),
            "{can:?}"
        );
        assert!(
            !cannot
                .iter()
                .any(|s| s == "改 docker 配置（daemon.json、compose 文件）"),
            "不能再说 docker 配置整体不可改：{cannot:?}"
        );
        assert!(
            cannot
                .iter()
                .any(|s| s.contains("不会自动改写 daemon.json") && s.contains("文件页手动编辑")),
            "{cannot:?}"
        );
        assert!(cannot.iter().any(|s| s == "删除数据卷"), "{cannot:?}");
        assert!(cannot.iter().any(|s| s == "构建镜像"), "{cannot:?}");
        assert!(
            notes
                .iter()
                .any(|s| s.contains("卸载 ZaoBot 不会停止容器或删除卷")
                    && s.contains("自行重启 docker")),
            "{notes:?}"
        );
    }
}
