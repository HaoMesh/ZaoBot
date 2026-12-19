# ZaoBot

面向 Linux 服务器的自用管理面板：Rust 单二进制 + SQLite，React 前端内嵌。目标是在
一个面板里完成宝塔/1Panel 的核心运维：站点与 nginx、Docker/Compose、数据库、文件与
终端、计划任务、SSL、SSH 与防火墙、监控告警、审计，以及受控的 AI Bot。

- 语言/框架：Rust 2024、axum 0.8、tokio、rusqlite；React 19 + Vite + Tailwind v4
- 支持系统：Debian 12+ / Ubuntu 22.04+ / RHEL 9+（glibc ≥ 2.34，x86_64）
- 默认端口：`20000`，默认自签 TLS（同端口只服务 HTTPS）

## 快速开始

```sh
sha256sum -c zaobot_<版本>_linux_amd64.tar.gz.sha256
tar xzf zaobot_<版本>_linux_amd64.tar.gz
sudo sh install.sh install
```

安装完成后访问 `https://<服务器IP>:20000`。自签证书的浏览器告警属正常，先核对
启动日志里的 SHA-256 指纹：

```sh
journalctl -u zaobot -n 50 --no-pager | grep -i tls
```

初始口令只在首次启动时打印一次：

```sh
journalctl -u zaobot -n 50 --no-pager | grep -A3 '初始管理员'
```

忘记口令时在服务器上重置：

```sh
sudo zaobot passwd --user admin
```

升级与卸载：

```sh
sudo sh install.sh upgrade zaobot_<版本>_linux_amd64.tar.gz
sudo sh install.sh uninstall            # 保留数据目录与 nginx 接管配置
sudo sh install.sh uninstall --purge    # 连同数据目录彻底移除（不可恢复）
```

## 设计约束

- **写能力只存在于剧本**：Bot 不获得任意 shell / SQL / 文件写；危险动作需要
  再认证或逐字确认，全部落审计与执行记录。
- **访问类变更可回滚**：SSH/防火墙/面板访问配置修改后，N 分钟内没有新的面板或
  SSH 登录就自动恢复（见 ADR-037、ADR-057）。
- **不锁定供应商**：GPL/AGPL 组件只作为独立外部服务接入，不链入本二进制。

## 文档

- 安装与升级：[docs/安装与升级.md](docs/安装与升级.md)
- 使用手册：[docs/使用手册.md](docs/使用手册.md)
- 安全说明：[docs/安全说明.md](docs/安全说明.md)
- 常见问题：[docs/常见问题.md](docs/常见问题.md)
- 架构决策记录：[docs/](docs/)（ADR-001 起）

## 开发

```sh
# 后端
cargo build
cargo test

# 前端（构建产物嵌入 crates/server/web/next）
cd web-next
npm ci
npm run dev     # 需要 ZAOBOT_DEV_API 指向一个运行中的面板
npm test
npm run build
```

Windows 上只编辑源码；编译/测试/打包通过 `python scripts/devbox.py` 在 Linux 构建机
上执行（`check` 为全量门禁，`test -p <crate>` 为定向测试）。发布用
`python scripts/release.py --version <版本> --container`。

构建缓存与旧产物不保留：

- `.cargo/config.toml` 关闭增量编译，并去掉 dev/test 调试符号，避免 `target/debug`
  随历史编译增长到几十 GB。
- NAS 构建机把 `target` 放在独立的 `/zao/app/zao-build/ZaoBot/target`，源码盘 `/app`
  只保留一个符号链接；迁移方式见 `docs/构建缓存清理.md`。
- 每次构建进入临界区后自动清理上次失败遗留的上传包与脚本；构建日志只保留 7 天。
- `target/release` 中超过 7 天未使用的编译中间产物自动清理，当前二进制始终保留。
- 本地源码快照与 `dist/release` 发布包均最多保留最新 5 个；当前正在生成的版本不删除。
  需要彻底重建时用 `build --fresh`。

## 许可证

MIT，见 [LICENSE](LICENSE)。第三方依赖的许可证以其各自声明为准。
