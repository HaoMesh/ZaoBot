# C32-01：fail2ban 状态路由的测试根覆盖（补运行时字段端到端）

> 状态：**待派发**（与 C31-01 并行；只改 `crates/server`，不碰前端）。
> Cycle 32，2026-12-07。
> 范围：`crates/server/src/routes_fail2ban.rs`、`crates/server/src/routes_waf.rs`（仅 F2bRoot 构造）。
> **不得改** `crates/playbook/src/f2b.rs` 的解析/写入逻辑、`crates/playbook/src/actions.rs`
> 的生产根（真实写动作仍用 `F2bRoot::production`）、API 形状、前端、冒烟脚本。

## 0. 背景

交接文档 2026-12-04 C1-04 记录：`GET /api/fail2ban` 的 8 个运行时字段
（`journalmatch`、`effective_journalmatch`、`logpath`、`effective_logpath`、
`total_failed`、`currently_banned`、`healthy`、`health_detail`）只有在宿主
`/etc/fail2ban/jail.d/00-zaobot-sshd.local` / `00-zaobot-waf.local` 存在时才会走
`fail2ban-client get` 正常路径；FRF 的 jail.d 为空，冒烟只能验证「读不到」降级路径。
根因之一是路由层写死 `F2bRoot::production()`（root=`/`），测试无法换测试根。

同时 `F2bRoot::production` 用 `zaobot_core::Config::default().data_dir`，绕过了
`AppState.cfg.data_dir`；在 `--data-dir` 自定义的实例里，WAF logpath 可能指向
`/var/lib/zaobot`，与真实数据目录不一致。本次一并修正。

## 1. 实现

### 1.1 路由改用 AppState 的根

`crates/server/src/routes_fail2ban.rs`：
- `show` 不再调 `F2bRoot::production`，改为：
  ```rust
  let root = F2bRoot::new(
      state.sys_root.clone(),
      state.cfg.data_dir.clone(),
      state.runner.clone(),
  );
  ```
- 抽一个 `pub(crate) fn root_for(state: &AppState) -> F2bRoot` 供 `routes_waf` 复用；
  注释写明：生产 `sys_root` 为 `/`、`cfg.data_dir` 为 systemd 传入的数据目录；
  测试用临时根与临时数据目录。

`crates/server/src/routes_waf.rs`：
- `fail2ban_status` 改用 `crate::routes_fail2ban::root_for(state)`。
- 其他 WAF 路径（`applied`、`block.log` 统计）已经用 `state.cfg.data_dir`，不动。

`crates/playbook/src/actions.rs` 的四个 `F2bRoot::production` **不要改**：真实写动作
必须保持 `/`；它们已有 `*_with` + `F2bRoot::new` 的单元测试路径。

### 1.2 路由级测试（新增）

在 `routes_fail2ban.rs` 的 `#[cfg(test)]` 里新增至少 3 个测试；复用现有
`temp_root`/`cfg`/`status_out` 夹具，补：

1. **完整运行时字段路径**：
   - 临时根写 `etc/fail2ban/jail.d/00-zaobot-sshd.local`（`[zaobot-sshd]`、`enabled = true`、
     `maxretry = 5`、`findtime = 10m`、`bantime = 1h`、`journalmatch = _SYSTEMD_UNIT=sshd.service`）；
   - `MockRunner` 返回：
     - `fail2ban-client status zaobot-sshd` → `Status for the jail: zaobot-sshd` +
       `` `- Filter: ``、`` `- Currently banned: 2 ``、`` `- Total banned: 7 ``、
       `` `- Banned IP list: 203.0.113.9 198.51.100.7 ``（按真实 beautifier 装饰头，
       参考 `crates/playbook/src/f2b.rs` 现有解析测试）；
     - `fail2ban-client get zaobot-sshd journalmatch` → 带 `These journal match...` 装饰的
       一行 `_SYSTEMD_UNIT=ssh.service`；
     - `fail2ban-client get zaobot-sshd logpath` → `/var/log/auth.log` 或「未配置」哨兵。
   - 用 `AppState::for_test` 构造状态，`st.sys_root = root`、`st.cfg` 的数据目录指向
     临时数据目录（若 `for_test` 的 cfg 已带临时目录就用它）；把 `st.runner` 换成
     `MockRunner`；`build_router` 发 `GET /api/fail2ban`（带测试登录态，参考同文件
     现有 `status_returns_the_interface_shape`/auth 测试）。
   - 断言 `jails.sshd` 的 `journalmatch` / `effective_journalmatch` / `logpath` /
     `effective_logpath` / `total_failed=7` / `currently_banned=2` / `healthy` 非空，
     `banned.sshd` 含两个 IP。
2. **没有 jail 文件**：`jails.sshd == null`、`jails.waf == null`，接口 200，不 500。
3. **数据目录生效**：临时数据目录下写 `waf/block.log`，WAF jail 文件存在时，
   `fail2ban-client get zaobot-waf logpath` 的返回值不影响接口；至少断言路由构造的
   `F2bRoot.data_dir()` 等于 `state.cfg.data_dir`（可用 `root_for(&st)` 单测），
   防止以后退回 `Config::default()`。

在 `routes_waf.rs` 现有测试里补一条：`fail2ban_status(&st)` 使用 `st.sys_root`
（临时根 + MockRunner 的 `status zaobot-waf` 输出），断言接口 `fail2ban` 字段来自
临时根而不是宿主 `/etc`。

### 1.3 硬线

- 只读路由仍是只读：不写宿主 `/etc/fail2ban`、不启动 `fail2ban-client` 真命令
  （测试用 `MockRunner`）。
- 不改 `F2bStatus` / `JailStatus` 的序列化字段名与默认值。
- 不新增鉴权例外；`GET /api/fail2ban`、`GET /api/waf` 仍需登录。

## 2. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter fail2ban
python scripts/devbox.py test -p zaobot-server --filter waf
python scripts/devbox.py clippy -p zaobot-server
```

- 新增测试全部通过；既有 `routes_fail2ban` / `routes_waf` 测试不回归。
- 不需要全量 `devbox.py check`，不跑前端、不跑冒烟。
- 证据写 `dist/verify/c32-01/`：两条测试输出、clippy 输出、改动摘要。

## 3. 交回内容

- 改动文件与 diff 摘要（特别说明 `actions.rs` 未改）；
- 新增测试名与断言覆盖的 8 个字段；
- 命令输出与任何残余风险（例如 fake client 装饰头与真实版本的差异）。
