# 验收：Linux 系统接口审计 S1–S3 修复（无人值守第 1 轮）

- 日期：2026-12-19
- 状态：三项已修复；clippy 全绿；全量测试仅剩 1 个 WSL 环境基线失败（与本次改动无关，见下）
- 输入：`docs/审计-2026-12-10-Linux系统接口.md` 的 S1 / S2 / S3
- 回滚点：`dist/snapshots/zaobot-20261219-125956-dev-start.tar.gz`

## 改动

### S1 只读文件读取（crates/files/src/read.rs）
- `read_text()` 改为只接受普通文件：`O_NONBLOCK | O_NOFOLLOW` 打开后对 fd 做 fstat，FIFO/字符设备/块设备/socket 一律拒绝。
- 新增 `read_bounded()`，读取量限制在 `max_bytes + 1`，`/dev/zero` 这类无界源不再能耗尽内存。
- 6 个回归测试：FIFO 拒绝不阻塞、`/dev/zero` 拒绝、软链到设备拒绝、无界设备有界读取、临界大小、st_size=0 的 procfs 文件不被截断。
- 语义差异（已确认可接受）：非普通文件返回 `FileError::Io`（不是 `TooLarge`），符合"只接受普通文件"目标。

### S2 PHP-FPM socket 决策（crates/sites/）
- 新增 `php.rs`：`socket_candidates()`（Debian 版本池 + RHEL `/run/php-fpm/www.sock` 等通用池）、宿主探测（判 socket 类型 + 可选试连）、`resolve()` 唯一决策入口。
- 只给 `php.version` 时不再硬编码单一路径：在候选里找宿主已确认存在的池；都确认不了就报错要求显式 `php_socket`。显式 socket 的渲染逐字不变。
- `crates/playbook/src/actions.rs` 的 `Action::SiteWrite` 改为：有 `php_sockets` 探测结果就传给 `generate_with_php_sockets`，否则 `generate_probing_host` 现场探测（不再猜路径）。
- 27 个新测试 + 3 个旧测试调整；playbook 的 `site_write_php_contains_fastcgi_meta_and_waf` 补显式 socket 参数保持断言。

### S3 Nginx 实例身份（crates/discover/ + crates/server/）
- `Component` 新增 `service_unit/service_binary/service_main_config`，随 Inventory 缓存。
- 探测 nginx 时读 systemd unit 的 ExecStart，只有二进制与 `find_binary` 一致才绑定 unit，否则身份不完整并明确失败。
- 新增 `NginxIdentity`，要求"绝对路径二进制 + 主配置 + unit + ExecStart 二进制"齐全；`ensure_matches_unit` 再校验一次。
- 宿主站点与整机编辑：`nginx -t -c <main_config>` 用探测二进制、`systemctl reload <detected_unit>` 用探测 unit，校验与重载同一实例；身份不完整时不写盘、不发命令。
- 边界：只自动识别名为 `nginx` 的 systemd unit；非 systemd 机器明确失败，不回退裸命令。

## 验证

在 WSL Ubuntu 26.04（原生 Rust 1.100，前端产物 130 文件内嵌）执行：

```
cargo fmt --all --check                                    # 通过
cargo clippy --workspace --all-targets -- -D warnings      # 通过（Finished，无 error）
cargo build --workspace                                    # 通过
cargo test --workspace                                     # 仅 1 个基线失败（见下）
```

单项确认：
- S1：`cargo test -p zaobot-files --lib read::tests` → 26 passed / 0 failed
- S2：`cargo test -p zaobot-sites --lib` → 169 passed / 0 failed（含全部新测试）
- S3：`cargo test -p zaobot-discover --lib` → 100 passed / 0 failed；`cargo test -p zaobot-server --lib routes_nginx` → 11 passed / 0 failed
- 跨 crate：playbook `site_write_php_contains_fastcgi_meta_and_waf` → passed；server `routes_site` 展示层 3 项 → passed

## 全量测试的唯一失败（基线问题，与本次改动无关）

`zaobot-files::policy::tests::reauth_covers_every_documented_family`：`/etc/resolv.conf 应当要求再认证`。

- 证据 1：改动前后 `crates/files/src/policy.rs` 的 SHA-256 完全一致（`1ea149a5…`），S1 只改 `read.rs`。
- 证据 2：用回滚快照里的**原始代码**在同一 WSL 跑同一测试，同样失败。
- 根因：WSL2 的 `/etc/resolv.conf` 是软链，canonicalize 后组件不再匹配 `etc/resolv.conf` 分支；FRF/Debian 真机是普通文件，交接文档记录全量通过。
- 处理：不扩大范围修改生产逻辑或测试去迁就 WSL；在 FRF 真机门禁时该测试应通过。

## dev 实例

- 地址 `https://127.0.0.1:20000`，已用修复后的二进制重启，登录 HTTP 200。
- 凭据：`dev-login-credential.txt`；数据目录 `/home/zok/.zaobot-dev-data`。
- 未部署到任何服务器（139 / 正式环境均未触碰），未建 git commit/push。
