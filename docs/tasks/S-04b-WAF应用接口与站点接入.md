# S-04b WAF 应用层：落盘、include、接口与站点接入

> 上线冲刺（ADR-022 决策二）。依赖 S-04a（`zaobot-waf` 的生成器与解析器）。
> 先读：`docs/ADR-022-上线冲刺与安全中心.md` 决策二、`docs/ADR-004-剧本引擎.md` §8、
> `docs/tasks/S-04a-WAF引擎与配置生成.md`、`crates/server/src/routes_env.rs`（纳管时有
> `00-zaobot.conf` 的服务端写法）、`crates/server/src/state.rs`、`crates/server/src/settings.rs`
> （若存在，按 M12-04 的设置存储写）、`crates/playbook/playbooks/site_create.yaml`。

## 做到什么

设置能保存，能一键生成并应用 WAF 配置；面板管理的站点默认接入 WAF；
能查看拦截日志与统计；能把 IP 交给 fail2ban 封禁。应用失败自动回滚。

## 可改文件

```
crates/playbook/src/vars.rs            Scope.zaobot（zaobot.data_dir / zaobot.nginx_include）
crates/playbook/src/engine.rs          注入 zaobot.* 的两个 setter
crates/playbook/src/actions.rs         include_ensure（幂等追加 include 行）
crates/playbook/src/guard.rs           include_ensure 的 written_paths
crates/playbook/src/playbooks/waf_apply.yaml      内置剧本
crates/playbook/src/playbooks/waf_disable.yaml    内置剧本
crates/playbook/src/builtin.rs                     清单 +2
crates/playbook/playbooks/site_create.yaml         server 块加一行 WAF include
crates/playbook/src/f2b.rs                        仅：f2b_apply 接受可选 data_dir（见 §六）
crates/playbook/playbooks/fail2ban_*.yaml         四个剧本补传 {{ zaobot.data_dir }}
crates/waf/src/logs.rs                            仅：修正「今日」的时区口径（见 §七）
crates/server/src/state.rs             set zaobot.data_dir / nginx_include
crates/server/src/routes_waf.rs        新建：设置、状态、应用、日志、统计、封禁
crates/server/src/lib.rs               路由注册
```

不许碰：`crates/waf`（S-04a 的产物，有 bug 写进回复）、`crates/server/web/**`（页面在 S-01）、
`scripts/**`、`crates/discover`、`crates/tools`。

## 一、`zaobot.*` 内置变量（ADR-004 §8）

- `Scope` 增加 `pub zaobot: BTreeMap<String, String>`；`vars::lookup` 认 `zaobot.<name>`，
  未注入的名字仍是错误
- `Engine` 增加 `zaobot: RwLock<BTreeMap<String, String>>` 与 `set_zaobot_value(k, v)`；
  `run_with` 把它克隆进 `Scope`
- `AppState` 创建 engine 后注入：
  - `zaobot.data_dir` = `cfg.data_dir`（字符串）
  - `zaobot.nginx_include` = 纳管记录里 `paths` 的第二个（`.../conf.d/00-zaobot.conf`）；
    未纳管 nginx 时不注入 → 引用它的剧本以「未配置」失败（fail-closed）
- 错误提示里列出可用变量；测试覆盖「未注入即报错」

## 二、`include_ensure` 动作（写）

args：`file`（zaobot 拥有的配置文件）、`line`（必须是 `include <绝对路径>;` 一行）。

- 幂等：文件里已有逐字相同的行 → ok，`fields.changed=false`
- 没有则追加（文件不存在则创建）；写前备份同目录 `.bak-zaobot-<秒>`
- 校验：`line` 不含换行/控制字符，必须以 `include ` 开头、`;` 结尾；`file` 必须是绝对路径
- `written_paths` 返回 `[file]`，由现有 guard 判定归属（00-zaobot.conf 在白名单里）
- 预演只输出将追加的行，不写文件
- 测试：追加/幂等/非法 line/guard 拒绝

## 三、内置剧本

### `waf_apply`（danger false，但会 reload nginx）

params：`http_conf`、`server_conf`、`ip_list`（三份文本，服务端生成后传入）。
步骤：

```
1. mkdir_p {{ zaobot.data_dir }}/waf
2. file_write {{ zaobot.data_dir }}/waf/http.conf      mode 0644
3. file_write {{ zaobot.data_dir }}/waf/server.conf    mode 0644
4. file_write {{ zaobot.data_dir }}/waf/ip-lists.conf  mode 0644
5. include_ensure file={{ zaobot.nginx_include }} line="include {{ zaobot.data_dir }}/waf/http.conf;"
6. nginx_test {}
7. nginx_reload { unit: nginx }
```

- 第 6 步失败时，回滚由引擎逆序执行 `file_write` 的 rollback（写前内容）与
  `include_ensure` 的 rollback（删除刚追加的行）——两个动作都要声明 rollback；
  `include_ensure` 的 rollback 是「仅当这次真的追加了才删除该行」
- 预演输出三份文件的写入计划与 include 行，不碰文件

### `waf_disable`

把 `http.conf` 写成「WAF 已关闭」的注释版（保留文件）、`server.conf` 写成空注释，
然后 `nginx_test` + `nginx_reload`。**不移除 include 行**（文件还在，行为中性）。

## 四、站点接入

`site_create.yaml` 的 server 块加：

```
include {{ zaobot.data_dir }}/waf/server.conf;
```

- WAF 未启用时 `server.conf` 只有注释，这行无副作用
- 已存在的站点（含 M11 导入的）不会自动获得这行——**WAF 状态接口要如实报告**
  「受保护站点 / 未受保护站点」：扫描 `{{ data_dir }}/nginx/sites-available/*.conf`
  是否含该 include 行；未受保护的给出该行原文，M16 站点生成器再自动化
- `site_create` 的黄金测试同步更新

## 五、接口（`routes_waf.rs`）

全部 `AuthUser`；读接口短组，写接口长组：

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/waf` | `{ enabled, applied, nginx_adopted, include_present, settings, coverage: {protected:[...], unprotected:[...]}, fail2ban }` |
| PUT | `/api/waf/settings` | 校验（`zaobot_waf::WafSettings::validate`）→ 存设置（键 `waf.settings`，JSON 字符串）→ 返回 `{ settings, preview: {http, server, ip_lists} }`，**不应用** |
| POST | `/api/waf/apply` | 读取已存设置 → `zaobot_waf::generate` → 跑 `waf_apply` 剧本（真跑；UI 负责确认）→ 返回 run 摘要 |
| POST | `/api/waf/disable` | 跑 `waf_disable` 剧本 |
| GET | `/api/waf/logs?lines=200&rule=&ip=` | 尾读 `data_dir/waf/block.log`（≤2000 行），过滤后返回 `{items: [BlockEntry]}` 与 `truncated` |
| GET | `/api/waf/stats` | 尾读最近 5000 行 → `zaobot_waf::summarize` |
| POST | `/api/waf/ban` | `{ ip }`；fail2ban 可用 → 跑 `fail2ban_ban`（jail=`waf`）；否则 400 并提示安装 |
| GET | `/api/waf/sources` | 受保护/未保护站点清单（同 coverage，供页面单独刷新） |

- 设置存储用 M12-04 的设置模块；键名 `waf.settings`，取值是 JSON 字符串；
  读取时反序列化失败 → 返回默认值并在响应里 `settings_error`
- 所有写操作都要 `audit`（动作、IP、结果）；apply 的 run 记录自然带审计

## 六、顺带修正：fail2ban jail 的 data_dir

S-03 的 `F2bRoot::production` 目前用 `Config::default().data_dir`（即 `/var/lib/zaobot`），
在 `--data-dir` 自定义的实例上会把 WAF 的 `logpath` 指错。`zaobot.data_dir` 机制在本任务落地后：

- `f2b_apply` 增加**可选**参数 `data_dir`：只用于拼 `logpath = <data_dir>/waf/block.log`，
  必须是绝对路径、不含换行/分号/引号；不传时保持现状
- 四个 `fail2ban_*.yaml` 剧本把 `data_dir: "{{ zaobot.data_dir }}"` 传给 `f2b_apply`
- 测试：传自定义 data_dir → jail 文本里的 logpath 跟着变；不传 → 旧行为
- 生产注入由 M14-03 的 state.rs 负责（`set_zaobot_value("data_dir", …)`），本任务只把
  Setter 做好并在 `AppState` 里注入（与 WAF 的注入点是同一处）

## 七、顺带修正：WAF 统计的「今日」时区

`zaobot_waf::summarize` 现在用 **UTC 日期**去比 `$time_iso8601` 的本地日期前缀。
服务器时区不是 UTC 时，「今日拦截」会在晚间/凌晨算错（例如 +08 的 06:00 还在算 UTC 的前一天）。

- 每条日志的 `at` 自带偏移（`+08:00` / `Z`）。`summarize` 里改为：对每条记录，
  用**它自己的偏移**把 `now_unix` 换算成当地日期，再与该记录 `at` 的日期前缀比较
- 无偏移/解析失败的记录按 UTC 处理
- 补测试：`+08:00` 的 23:30 记录在 UTC 已是次日时仍计入当天；UTC 记录行为不变；
  混合偏移不 panic
- 只改 `crates/waf/src/logs.rs` 与它的测试；`parse_line`/`WafStats` 形状不变

## 八、测试（≥ 22）

| 组 | 用例 |
|---|---|
| zaobot 变量 | 未注入报错；注入后渲染；`set_zaobot_value` 生效 |
| include_ensure | 追加、幂等、非法 line、备份、预演不写、guard 拒绝非白名单文件 |
| 剧本 | waf_apply 七步、危险标记、失败回滚顺序；waf_disable 中性输出 |
| 设置 | 默认值；非法 JSON 回退；字段校验错误文案；PUT 只存不应用 |
| 接口 | GET 形状；coverage 扫描（有/无 include 行）；apply 调剧本参数正确；logs 过滤与上限；stats 透传；ban 的两条路径 |
| 站点模板 | site_create 含 WAF include；旧站点不被改动 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py test -p zaobot-waf
python scripts/devbox.py check
```

## 硬约束

1. 不碰 `crates/waf`；配置文本只能来自 `zaobot_waf::generate`
2. 不提供任意文件写接口；`include_ensure` 的 file 过 guard
3. apply 失败必须回滚到旧配置并 reload；不许留下「一半新一半旧」
4. 不自动启用 WAF（默认 `enabled=false`）
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `zaobot.*` 注入点与未纳管 nginx 时的失败路径
- include_ensure 的 rollback 怎么保证「没追加就不删」
- coverage 扫描的成本（站点数 × 文件读取）与缓存策略
- apply 失败回滚后 nginx 是否 reload 过两次，为什么
- 如果 `nginx_test` 的 unit 名不是 `nginx`，怎么让用户改
