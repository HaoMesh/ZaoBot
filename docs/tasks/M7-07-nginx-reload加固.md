# M7-07 `nginx_reload` 加固

> 任务书。与 M7-01 ~ M7-05 无依赖，只改 `crates/playbook` 里的一个动作与两个剧本。
> 上位文档：`docs/ADR-008-站点生命周期.md` 的「已知缺口」一节

## 背景

`nginx_reload` 现在的实现是：

```rust
let out = run(runner, "systemctl", &["reload".into(), "nginx".into()], 60).await?;
```

三个问题，按严重程度排：

**1. 它不认纳管的是哪个 nginx。** 硬编码 `systemctl reload nginx`。
在 FRF 上实测：那台机器的 `nginx.service` 是个 LSB 脚本（`/etc/init.d/nginx reload`），
而且机器上同时跑着两个 nginx master（宝塔的 + 容器里的）。
如果面板纳管的是自编译的、单元名不同的 nginx，这条命令 reload 的是**另一个**。

**2. reload 之后不确认 nginx 还活着。** `nginx -t` 只检查语法，
reload 时 nginx 可能因为运行时问题（端口被占、证书文件读不到、worker 起不来）挂掉。
现在只要 `systemctl` 返回 0 就报「已重载」。

**3. 错误消息不分类。** systemd 在单元没有 `ExecReload` 时返回
`Job type reload is not applicable for unit nginx.service`，这句话对用户毫无意义。

## 可改动的文件

```
crates/playbook/src/actions.rs                nginx_reload 实现 + 单测
crates/playbook/playbooks/site_create.yaml    加 nginx_unit 参数，传给 reload
crates/playbook/playbooks/site_delete.yaml    同上
```

**不要碰**：`crates/server`（纳管时存单元名的事，等这个任务做完再说）、`web/`、`crates/sites`。

## 第一部分：`nginx_reload` 加 `unit` 参数

| 名字 | 类型 | 必填 | 默认 | 说明 |
|---|---|---|---|---|
| `unit` | 字符串 | 否 | `nginx` | systemd 单元名 |

单元名的校验复用 `zaobot_tools::UnitName`（`crates/tools/src/types.rs` 里已有，
接受 `[A-Za-z0-9:_.@-]`，拒绝空串与超长）。不要自己写正则。

```rust
let unit = match a.opt("unit") {
    Some(u) => zaobot_tools::UnitName::new(u).map_err(|e| format!("unit：{e}"))?,
    None => zaobot_tools::UnitName::new("nginx").expect("默认值不可能是非法的"),
};
```

## 第二部分：reload 后确认还活着

```
systemctl reload <unit>
  ├─ 失败 → 按下面第三部分分类报错
  └─ 成功 → systemctl is-active <unit>
              ├─ active   → Ok
              └─ 不是     → Err「reload 命令成功了，但 <unit> 现在是 <state>。立刻检查日志。」
```

`is-active` 的退出码非 0 就是没起来（`active` 才是 0）。用 `zaobot_tools::CmdOutput::success()` 判断。

错误消息里要带 `journalctl -u <unit> -n 50` 这个提示，让用户知道下一步做什么。

## 第三部分：错误分类

| stderr 含 | 报错 |
|---|---|
| `not found` 或 `not loaded` | `<unit> 不存在。这台机器上的 nginx 可能不是 systemd 管理的。` |
| `not applicable` | `<unit> 没有 ExecReload，不支持平滑重载。用剧本的「重启」代替，或者手工改单元的 ExecReload。` |
| `permission denied` / `Access denied` | `权限不足。面板需要以 root 运行才能重载服务。` |
| 其它 | `nginx reload 失败：<首行>` |

顺序有讲究：先判 `not applicable` 再判 `not found`——因为
`Job type reload is not applicable for unit nginx.service` 里两个词都可能出现。

## 第四部分：`nginx_test` 的权限错误分类

人工验证 reload 时发现的：以普通用户身份跑 `nginx -t`，报的是

```
[emerg] open() "/www/server/nginx/logs/nginx.pid" failed (13: Permission denied)
nginx: configuration file /www/server/nginx/conf/nginx.conf test failed
```

配置本身没问题，是没权限打开 pid 文件。面板以 root 跑不会遇到，但开发模式会，
然后用户去查一个不存在的语法错误。

在 `nginx_test` 里加一个判断：stderr 含 `Permission denied`（大小写不敏感）时，

```
Err("没有权限读取 nginx 的运行时文件（pid 文件或日志），校验需要 root。     原始输出：<首行>")
```

判断顺序：**先判权限，再判通用失败**。因为权限失败时 stderr 里同时也有
"configuration file ... test failed"，先判通用失败会吞掉真正的原因。

## 第五部分：两个剧本传参

`site_create.yaml` 与 `site_delete.yaml` 的 params 里各加一项：

```yaml
  - name: nginx_unit
    label: nginx 服务单元
    kind: string
    default: nginx
    help: systemd 单元名。自编译或自定义单元名的机器要改这里
```

`reload` 步骤改成：

```yaml
  - id: reload
    name: 重载 nginx
    action: nginx_reload
    args:
      unit: "{{ params.nginx_unit }}"
```

## 完成标准

1. `python scripts/devbox.py test` 全过（基线 233 + M7 其它任务新增的）
2. clippy 零警告
3. 单测 ≥ 5 个，用 `MockRunner` 打桩覆盖：
   - `reload` 成功 + `is-active` 成功 → Ok，text 含单元名
   - `reload` 成功 + `is-active` 输出 `failed`（退出码非 0）→ Err，消息含「立刻检查」
   - `reload` 失败 stderr 含 `not applicable` → Err，消息含「不支持平滑重载」
   - `reload` 失败 stderr 含 `not found` → Err，消息含「不存在」
   - 预演模式（`dry=true`）→ Ok，plan 里是 `systemctl reload <unit>`，且**不调用 is-active**
4. 两个剧本的 `requires.adopted` 与 `danger` 标记保持不变
5. 参数名 `nginx_unit` 与动作参数名 `unit` 不一致是**有意的**（避免与剧本的
   `unit` 语义混淆，比如 `service_restart` 里的 `unit` 是服务名）。在剧本的 help 里说清楚。

## 验收命令

```bash
python scripts/devbox.py test
ssh frf 'export PATH=$HOME/.cargo/bin:$PATH; cd /app/github/ZaoBot && cargo clippy --all-targets 2>&1 | grep -cE "^(warning|error)"'   # 期望 0
```

**不要**在这台机器上真跑 `systemctl reload nginx`（它服务着另外 6 个项目）。
真实执行的验证由主模型一次性完成，不归这个任务。

## 交付时请说明

- `is-active` 失败时你返回的完整错误消息（贴原文）
- 为什么错误分类里 `not applicable` 要排在 `not found` 之前
- 预演模式下你怎么保证不调用 `is-active`
