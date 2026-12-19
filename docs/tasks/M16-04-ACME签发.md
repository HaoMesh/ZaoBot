# M16-04 ACME 签发与续期

> **修订（2026-11-22，对照当前代码）**：M16-01 落地时**没有**实现 HTTPS（`SiteSpec.https`
> 只是 `serde_json::Value` 占位，`generate.rs` 只生成 HTTP server 块），本任务必须补齐，
> 否则 M16-03 的证书库与 F-18 的 HTTPS 页签都落不了地。追加范围：
>
> **1. 类型（`crates/sites/src/spec.rs`）**
>
> ```rust
> #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
> #[serde(deny_unknown_fields)]
> pub struct HttpsFiles { pub cert: String, pub key: String, #[serde(default)] pub hsts: bool }
>
> #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
> #[serde(rename_all = "lowercase", deny_unknown_fields)]
> pub enum Https { Files(HttpsFiles) }   // 序列化形态：{"files":{"cert":…,"key":…,"hsts":…}}
> ```
>
> 把 `SiteSpec.https` 从 `Option<serde_json::Value>` 改为 `Option<Https>`；`deny_unknown_fields`
> 保持不变（手改坏的规格按外部配置处理）。`validate` 加：两个路径必须是绝对路径、
> 不含空白与 `;` `{` `}` `$`；`hsts` 任意。ADR-017 里的 `cert_id` 来源由 server/前端在
> 写 spec **之前**解析成路径，`crates/sites` 不认识证书库。
>
> **2. 生成器（`crates/sites/src/generate.rs`）**
>
> `GenCtx` 增加：
> ```rust
> pub nginx_version: Option<(u16, u16, u16)>,   // None → 用旧写法（listen 443 ssl http2;）
> pub acme_webroot: Option<String>,             // 生产恒为 Some(<site_root>/acme)
> ```
> `generate` 的行为：
> - **无论是否 HTTPS**，每个 server 块都输出
>   `location /.well-known/acme-challenge/ { root <acme_webroot>; }`（`acme_webroot` 为 Some 时），
>   位置放在 server 块内最前、类型内容之前；这是 M16-04 的 ACME 前提。
> - `https: None`：保持现有单 HTTP 块（listen `spec.listen_port()`，含 IPv6 行）。
> - `https: Some(files)`：两个 server 块——
>   1. HTTP 块：`listen <listen_port>;` + server_name + ACME location + `location / { return 301 https://$host$request_uri; }`
>   2. TLS 块：`listen 443 ssl;`（nginx_version ≥ (1,25,1) 时追加 `http2 on;`，否则写成
>      `listen 443 ssl http2;`）+ `ssl_certificate` / `ssl_certificate_key` +
>      `ssl_protocols TLSv1.2 TLSv1.3;` + `ssl_session_cache shared:SSL:10m;` +
>      `ssl_session_timeout 1d;` + `ssl_prefer_server_ciphers off;` +
>      `hsts=true` 时 `add_header Strict-Transport-Security "max-age=31536000" always;`，
>      然后是日志行、WAF include、类型内容（与 HTTP 块共用渲染函数，不许复制一份分叉）。
>   3. 自定义片段（`spec.snippets`）的 include **不在本任务**：字段由 M16-05 添加，
>      本任务不要提前加字段；M16-05 会在 WAF include 之后补这一行。
> - `nginx -v` 解析函数 `parse_nginx_version("nginx version: nginx/1.26.1")`（suffix 忽略）
>   放 `crates/sites`，带单测。
>
> **3. `site_write` 动作（`crates/playbook/src/actions.rs`）**
> - 用现有 runner 跑 `nginx -v`（stderr 一并捕获；失败或解析不了一律 `None`），缓存到
>   本进程的 `OnceLock`，不要把版本写死在配置里；
> - `ctx.acme_webroot = Some(format!("{site_root}/acme"))`（目录由 `cert_issue` 先 `mkdir -p`；
>   `site_write` 只写配置，不建目录）；
> - `site_apply` 剧本参数不变；`spec` JSON 里出现 `https.files` 即生成 TLS 块。
>
> **4. 黄金文件**：新增 `https-static.conf`、`https-proxy.conf` 两份（含 ACME location、
> 证书两行、HSTS 开关两种），现有 7 份黄金文件只在「纯 HTTP 站也包含 ACME location」
> 这一点上更新，其余逐字不变。
>
> **5. 测试追加（≥ 8）**：https 反序列化往返；validate 路径规则；两个 server 块与 ACME location；
> 证书/私钥两行；HSTS 开关；`1.25.1` 与 `1.24.0` 两种 http2 写法；纯 HTTP 站也含 ACME location；
> `nginx_version=None` 的退化写法。
>
> 文件范围相应追加：`crates/sites/src/spec.rs`、`generate.rs`、`crates/sites/tests/golden/*.conf`、
> `crates/playbook/src/actions.rs`。ACME 动作与接口部分照下文执行。

> 依赖 M16-03（证书库）。先读 `docs/ADR-017-站点类型与HTTPS.md` 决策四、
> `crates/playbook/src/actions.rs` 里现有的 `certbot_renew`。

## 做到什么

用 certbot 的 webroot 模式为一个**面板管理的域名**签发证书，写进证书库，
站点可以引用它。续期交给 certbot 自己的 timer，面板只提供「现在续期」。

## 可改文件

```
crates/playbook/src/actions.rs                 新动作 certbot_issue；扩展 certbot_renew
crates/playbook/playbooks/cert_issue.yaml      新建
crates/playbook/src/builtin.rs                 内置清单 +1
crates/server/src/routes_certs.rs              POST /api/certs/acme、POST /api/certs/{id}/renew
crates/server/src/lib.rs                       路由注册（短组？见下）
```

不许碰 `crates/sites`、`crates/server/web/**`、`scripts/**`。

## 一、动作 `certbot_issue`

```yaml
action: certbot_issue
args:
  domain: example.com
  webroot: /var/www/example.com
  email: ops@example.com          # 可空 → 用 --register-unsafely-without-email
  staging: false                  # 预演环境/Pebble 用
  server: null                    # 可选，覆盖 --server（Pebble 用）
  ca_bundle: null                 # 可选；非空时以 REQUESTS_CA_BUNDLE 环境变量传给 certbot
                                  # （Pebble 的自签端点需要；M12-02 的 CmdSpec.env）
```

`ca_bundle` 只允许绝对路径且文件存在。命令行的 `--server` 与 `env` 的分工写进动作注释：
`--server` 指定 ACME 目录，`REQUESTS_CA_BUNDLE` 让 certbot 信任那个自签端点。

命令（argv，不含 shell）：

```
certbot certonly --webroot -w <webroot> -d <domain>
        --non-interactive --agree-tos
        [ -m <email> | --register-unsafely-without-email ]
        [ --staging ]
        [ --server <url> ]
```

- `domain` 过现有 `is_domain` 规则（engine 里已有，复用）
- `webroot` 绝对路径且必须已存在（`dir_stat` 的语义；不存在 → 明确失败，
  不让 certbot 自己报一个难懂的错）
- 超时 300 秒
- 成功后：`StepOutput.stdout` 取 certbot 最后三行；`StepOutput.artifact` 写
  `/etc/letsencrypt/live/<domain>`（server 层据此入库）
- 失败：stderr 第一行进错误；**预演不调用 certbot**，只输出命令行
- 走 `run_as`？certbot 需要 root（写 /etc/letsencrypt、绑 80 由 nginx 提供）。
  面板本身是 root，正常执行即可

## 二、扩展 `certbot_renew`

现在只跑 `certbot renew`（全部）。加参数：

```yaml
args:
  cert_name: example.com      # 可选；给了就是 --cert-name
  dry_run: true               # 可选；映射到 --dry-run（与剧本的 dry_run 不是一回事，命名见下）
```

- 参数名用 `check_only` 而不是 `dry_run`，避免与引擎的预演同名混淆（这是本任务的一个小修正）
- 引擎预演时不调用 certbot；`check_only: true` 时真跑但加 `--dry-run`（向 Let's Encrypt 的
  预演端点验证，不消耗限额）
- 超时 300 秒

## 三、接口

```http
POST /api/certs/acme
{ "domain": "example.com", "email": "ops@example.com", "staging": false }
→ { "item": CertView, "run": RunRecord }
```

流程（这是 server 层的编排，与「站点导入」类似）：

1. 校验 `domain` 是**面板管理的站点**的主域名或别名：扫 `sites-available/*.conf` 的
   zaobot-meta（复用 M16-01 的 parse）；不是 → 400「该域名不是面板管理的站点」
2. 决定 webroot：静态站 → `spec.root`；proxy/php → `<site_root>/acme`
   （生成器在 HTTPS 站的 80 块里已有 `/.well-known/acme-challenge/`；**HTTP 站还没有**——
   所以 M16-07 的「申请证书」流程要先把这个 location 加上。本任务的做法：
   webroot 用 `<site_root>/acme`，由 `cert_issue` 剧本先 `mkdir_p`；如果站点当前是纯 HTTP
   且没有该 location，签发会 404——**在 400 里提前拒绝**：
   「站点还没有为 ACME 预留验证路径，请先在该站点上启用 HTTPS（会自动加）」。
   这是产品上的循环依赖，处理方式见「已知问题」）
3. 跑 `cert_issue` 剧本（engine，同步等待）
4. 成功后 `inspect_cert` 读 `/etc/letsencrypt/live/<domain>/{fullchain,privkey}.pem`，
   写 `certificates` 行（`source:'acme'`，`name` 用 domain）
5. 返回证书与执行记录；失败返回 400 带失败步骤

```http
POST /api/certs/{id}/renew
→ { "run": RunRecord }
```

只允许 `source:'acme'` 的行；其它 400「该证书不是面板签发的，无法在这里续期」。

两条都进「长」组（M12-03 的超时分组：certbot 可能超过 30 秒）。

## 已知问题：HTTPS 与 ACME 的先后

新站第一次签证书时：站点是纯 HTTP，没有 acme-challenge location；
要签证书得先有该 location；而生成器的 HTTP 站模板还没写它。

本任务的解法（写进代码注释与 UI 文案）：

- **所有站点（含纯 HTTP）的生成器都输出 `/.well-known/acme-challenge/` 的 location**。
  这对 HTTP 站无害，还省掉一次「先改配置再签发」。M16-01 的生成器需要加这一条——
  **若 M16-01 已合入且没有它，在本任务里补**（改写 `generate.rs` 一行 + 黄金文件），
  并在回复里说明
- 历史站点（M7 用 `site_create` 建的）没有该 location：申请证书前先对它跑一次 `site_apply`
  （前端做），或者手工加。400 的提示里写清楚

## 四、续期

- **面板不接管 `certbot.timer`**。安装 certbot 的发行版包自带 timer；面板的证书页
  显示「由系统 certbot.timer 续期」与上次/下次的粗略信息（`systemctl list-timers certbot`
  解析可以不做，只放一句说明）
- 「现在续期」按钮 → `certbot_renew` 剧本（`cert_name` 绑该证书的域名）
- 到期 30 天内且 `source:'acme'` 时，证书页显眼提醒；这是展示层的事（M16-07）

## 五、测试（≥ 12）

| 组 | 用例 |
|---|---|
| issue 解析 | domain 非法拒绝；webroot 不存在拒绝；email 空时命令行含 `--register-unsafely-without-email`；staging 映射 `--staging`；server 覆盖 |
| issue 预演 | 不调用 certbot，plan 是完整命令行 |
| renew | `cert_name` → `--cert-name`；`check_only` → `--dry-run`；没有 check_only 时不带 |
| 接口 | 域名不在面板站点里 → 400；静态站的 webroot 取 spec.root；proxy 站取 site_root/acme；非 acme 证书调 renew → 400 |
| 端到端（引擎跑假 certbot） | MockRunner 成功 → 证书入库、路径正确；MockRunner 失败 → 不入库、返回失败步骤 |
| 生成器 | HTTP 站也含 acme-challenge location（补丁后的黄金文件） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
```

真实 ACME 留给 M16-08（Pebble 沙箱）。

## 硬约束

1. 不引新 crate；certbot 走命令行
2. 预演绝不调用 certbot
3. 不接管、不修改 certbot 的 timer 与配置（`/etc/letsencrypt/cli.ini` 不碰）
4. `certbot_renew` 的参数改名（`dry_run` → `check_only`）要同步它的现有调用点，
   一处不许漏
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- M16-01 的生成器最终有没有 acme-challenge location；没有的话你补的那一行
- 域名必须是面板站点的校验放在哪一层，Agent 提议的签发怎么保证这一步不绕过
- 真实 certbot 的失败信息里最常见的两类是什么（如果你在 FRF 上试过）
- `--register-unsafely-without-email` 要不要允许（不给邮箱的证书到期提醒收不到）
