# M16-02 `site_write` 动作与 `site_apply` 剧本

> **修订（2026-11-21）**：先读 M16-01 的「〇、修订」。`site_apply` 调生成器时必须传
> `GenCtx.waf_include = <zaobot.data_dir>/waf/server.conf`（引擎已有内置变量 `{{ zaobot.data_dir }}`，
> 未注入时 fail-closed）；验收加一条「保存一次站点后它仍在 `GET /api/waf` 的 coverage.protected 里」。
> 文件备份名沿用现行的 `<path>.bak-zaobot-<unix>`（S-04b 定的），不要另起一套。

> 依赖 M16-01（`SiteSpec` 与 `generate`）、M14-02 的动作扩展方式。
> 先读 `docs/ADR-017-站点类型与HTTPS.md` 决策五、`crates/playbook/src/actions.rs`、
> `crates/playbook/playbooks/site_create.yaml`。

## 做到什么

剧本里能用一份 `SiteSpec` 生成并落盘 nginx 配置（先备份），随后启用、校验、重载。
`site_create` 不删——它继续服务旧前端；新前端用 `site_apply`。

## 可改文件

```
crates/playbook/Cargo.toml                 加 zaobot-sites 依赖（若还没有）
crates/playbook/src/actions.rs             新动作 site_write
crates/playbook/src/guard.rs               若 site_write 的路径不在白名单（应当在）
crates/playbook/playbooks/site_apply.yaml  新建
crates/playbook/src/builtin.rs             内置清单加一
```

不许碰 `crates/sites`（M16-01 的产物）、`crates/server`、`crates/server/web/**`。

## 一、动作 `site_write`

```yaml
action: site_write
args:
  spec: '{"v":1,"type":"static","domain":"example.com","root":"/var/www/example.com"}'
  site_root: /var/lib/zaobot/nginx
  backup_dir: /var/lib/zaobot/backups/sites
```

- `spec` 是 JSON 字符串（剧本参数渲染后传入；预演里它就是计划的一部分）
- 动作内部：
  1. `serde_json::from_str::<SiteSpec>` → 失败 `bad_args`，错误带 JSON path
  2. `validate(&spec)` → 逐条列出字段错误
  3. `ctx = GenCtx { site_root, domain: spec.domain, nginx_version: detect(), acme_webroot: … }`
     - nginx 版本：动作执行时跑一次 `nginx -v`（stderr 里有版本），缓存进进程级 `OnceLock`；
       失败用 `(1, 24, 0)` 并在 `StepOutput.stderr` 里留一行说明
     - `acme_webroot`：`https` 非空时用 `<site_root>/acme`（生成器只把它写进 location，
       动作不创建目录；M16-04 负责建）
  4. `generate()` → 文本
  5. 目标路径 `<site_root>/sites-available/<domain>.conf`；**已存在则先备份**到
     `<backup_dir>/<domain>-<时间戳>.conf`（同一目录超过 10 份删最旧）
  6. 原子写：临时文件 + rename，mode 0644
- **动作自己不写 `sites-enabled` 软链**——那是下一步 `symlink` 的事，保持剧本可读
- 预演（dry_run）：不写文件，`plan` 里放生成配置的**前 5 行** + 一句「共 N 行」，
  `StepOutput.stdout` 为空
- 写路径在 ADR-007 白名单内（`site_root` 由参数给，但动作要校验它：
  必须是绝对路径、不在宿主配置根里——复用 guard 的判断或直接拒绝 `/etc` 前缀）

`written_paths()`：`site_write` 记 `<site_root>/sites-available/<domain>.conf`
（与 `file_write` 的语义一致：它写的就是这一个文件）。

## 二、剧本 `site_apply`

```yaml
id: site_apply
name: 站点应用（nginx）
description: 按站点规格生成配置、启用、校验并重载；校验失败自动回滚。
category: 站点
requires:
  adopted: nginx
params:
  - name: spec            # JSON 字符串
  - name: site_root       # path，缺省 /var/lib/zaobot/nginx
  - name: backup_dir      # path，缺省 /var/lib/zaobot/backups/sites
  - name: nginx_unit      # string，缺省 nginx
steps:
  site_write        (spec, site_root, backup_dir)
    rollback: unlink 配置文件？——见下
  symlink           站点配置 → sites-enabled/<domain>.conf（幂等）
  nginx_test
  nginx_reload
  require_path      sites-enabled/<domain>.conf expect=symlink origin=output
```

域名从 spec 里取不到模板变量？剧本模板只能取 params。所以 `params` 增加一个 `domain`
（必填），`site_write` 也拿它做「spec.domain 与 params.domain 一致」的复核。
不一致直接 `bad_args`（防止前端传串）。

回滚：

- `site_write` 的回滚只删它刚写的文件——但如果它是**覆盖**已有文件，回滚应当还原备份。
  引擎的回滚是逆序动作，没有「还原备份」原语。本任务的做法：
  `site_write` 在覆盖前备份后，把备份路径写进 `StepOutput.artifact`；
  回滚步骤用一个新的**小动作** `restore_backup`？这超出本任务范围。
  **简化决定**：`site_apply` 里 `site_write` 不声明回滚（覆盖的情况下删掉新文件也救不回来）；
  备份文件留在磁盘上，报告里列出备份路径，失败提示「配置已回滚到上一份？」——
  不，写明「配置文件已被本次覆盖，备份在 <路径>」。
  建站（target 不存在）时回滚 = unlink，这种情况由 `site_write` 自己判断：
  目标原本不存在 → 在 `StepOutput` 里带 `created: true`，剧本无法条件回滚，
  所以**统一不回滚文件**，靠备份与报告说明。这是对「失败自动还原」的刻意放宽，
  写进 YAML 注释，M16-07 的界面在失败报告里展示备份路径
- `symlink` 的回滚保持现状（unlink）
- `nginx_test` 失败不会破坏运行中的 nginx（配置未 reload），备份仍在

## 三、`site_create` 的关系

保留不动。M16 期间旧前端继续用它；M12-30 切换后它仍作为「建静态站」的简化入口存在，
参数语义与 `site_apply` 不同（`site_create` 不收 aliases/https）。

## 四、测试（≥ 14）

| 组 | 用例 |
|---|---|
| spec 解析 | 合法 spec 通过；域名与 params.domain 不一致拒绝；坏 JSON 报 bad_args |
| 生成 | 静态站写出的文件内容 = generate 的输出；目标不存在时不产生备份；覆盖时产生备份且内容为旧版本 |
| 备份保留 | 11 次覆盖后备份目录 10 个文件，最旧被删 |
| 原子写 | 写入失败（目标目录只读）不留临时文件 |
| 路径 | site_root 为 `/etc/nginx` → 拒绝；相对路径 → 拒绝 |
| 预演 | dry_run 不写文件；plan 含前 5 行与总行数 |
| 剧本 | `site_apply` 加载成功；步骤顺序与回滚声明正确；内置数 +1（前后数字） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py check
python scripts/smoke-agent.py
```

冒烟里的假 nginx 沙箱：用 `site_apply` 建一个站，断言配置文件内容含 `zaobot-meta`、
`nginx -t`（假脚本）被调用、reload 被调用。如果现有冒烟段已经覆盖 `site_create`，
本任务在回复里说明新剧本尚未被冒烟覆盖、留给 M16-08。

## 硬约束

1. 动作不写 `sites-enabled`；启用由剧本的 `symlink` 完成
2. 备份与保留规则与 ADR-016 的宿主配置备份一致（10 份、按时间删最旧）
3. 不改 `site_create.yaml`
4. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `site_write` 的「不回滚覆盖」这个决定你怎么看，有没有更简单又可回滚的做法
- nginx 版本探测放在动作执行期还是启动期，为什么
- 内置剧本数的前后变化
- 预演的 plan 里放前 5 行，你觉得够不够让人判断「这是我要的配置」
