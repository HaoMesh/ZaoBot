# B-01 站点规格：PHP / 反向代理（后端）

> 依据 `docs/ADR-024-网站与Docker信息架构.md`。在 M16-01/02 的基础上**只做本期需要的子集**：
> `static`（含 HTML）/ `php` / `proxy` 三种生成器；其余类型在枚举里保留、生成时返回「尚未上线」。
> 先读：`docs/tasks/M16-01-站点规格与生成器.md`（含「〇、修订」里的 WAF include 规则）、
> `docs/tasks/M16-02-site_write与site_apply.md`（含修订）、`docs/ADR-017-站点类型与HTTPS.md`、
> `crates/sites/src/lib.rs`（`Site` 与 `parse_conf`）、`crates/discover/src/php.rs`、
> `crates/playbook/playbooks/site_create.yaml`、`crates/playbook/src/actions.rs`、`crates/server/src/routes_site.rs`。

## 一、SiteSpec 与生成器（`crates/sites`）

1. `SiteSpec`（`spec.rs`）：`v`, `kind`(php|proxy|static|html|java|node|go|python|other),
   `domain`, `aliases`, `remark`, `root`, `listen`, `php{version,socket}`, `proxy{upstream,send_host}`,
   `origin`(zaobot|import|docker), `container{name,port}`, `https`(本期只读占位), `max_body`。
2. `generate(spec, ctx)`（`generate.rs`）：
   - `php`：`index index.php index.html`；`location ~ \.php$ { include fastcgi_params; fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name; fastcgi_pass <socket>; }`；
     socket 默认 `/run/php/php<version>-fpm.sock`，版本来自请求；拒绝 `..`、非绝对路径。
   - `proxy`：`location / { proxy_pass <upstream>; proxy_set_header Host <send_host|$host>; proxy_set_header X-Real-IP $remote_addr; proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for; proxy_set_header X-Forwarded-Proto $scheme; }`；
     upstream 只接受 `host[:port]`（host 为域名/IPv4/IPv6 字面量），**不接受 scheme、路径、查询串**。
   - `static`/`html`：现有行为。
   - 其余 kind：`Err("该站点类型尚未上线")`。
   - **WAF include**：内容 server 块里必须写 `include <waf_include>;`（`GenCtx.waf_include` 注入；
     未配置时不写并明确记日志），与 `site_create.yaml` 逐字一致；HTTPS 的 80 跳转块不加（本期无 HTTPS）。
   - 文件头写 `# zaobot-meta: {json}`（单行），`parse_conf` 能读回 remark/kind 等字段。
3. 读取：`Site` 增加 `kind`, `remark`, `php_version`, `proxy_upstream`, `origin`, `container`（从 zaobot-meta 读；
   手写配置没有 meta 时 kind 推断为 static/proxy：有 `proxy_pass` 即 proxy，有 `fastcgi_pass` 即 php，否则 static）。
4. 黄金文件测试：php（FastCGI socket/tcp）、proxy（send_host 省略/给定）、static、带 WAF include 与不带；
   非法 upstream（含 `http://`、`/`、空格）、非法 socket；未上线类型。

## 二、动作与剧本

5. 新动作 `site_write`：参数为扁平字段（domain/kind/root/listen/aliases/remark/php_version/php_socket/
   proxy_upstream/proxy_send_host/waf_include/…），内部构造 `SiteSpec` 并调用 `generate`，原子写入
   `<site_root>/sites-available/<domain>.conf`；预演只输出配置摘要与将写入的路径，不落盘。
6. 剧本 `site_create` 改为调用 `site_write`（参数新增 kind/remark/php_version/proxy_*，旧的 root/listen 保持兼容）；
   保持「启用 → nginx -t → reload → 失败回滚」的顺序不变。
7. `site_apply`（覆盖已存在站点）沿用 M16-02 的定义，本期实现；备份名沿用 `<path>.bak-zaobot-<unix>`。
8. `written_paths` 与 `guard` 登记 `site_write` 的路径；`is_known_action` 更新。

## 三、接口

9. `GET /api/sites` 与 `GET /api/sites/{domain}` 返回新增字段（kind、remark、php_version、proxy_upstream、
   origin、container）。**旧字段不删**，前端兼容。
10. `GET /api/sites/php-versions`：返回 `{ versions: [{version, socket, fpm_running}], source: "discover" }`；
    复用 `crates/discover/src/php.rs`，非 root 读不到时返回空列表 + hint，不 500。
11. 不需要新写接口；创建走现有 `/api/playbooks/site_create/run`。

## 四、测试与验收

- `crates/sites` 黄金文件与解析（≥ 18 条新增）；`crates/playbook` 动作/剧本/回滚（≥ 10）；
  `crates/server` 列表字段与 php-versions（≥ 6）。
- `devbox.py check` 基线 1304，只增不减；fmt/clippy 干净。
- 冒烟：第 19 段之前新增**第 20 段「站点类型」**，用假 nginx 沙箱：
  建 php 站（socket 用假路径）、proxy 站（`127.0.0.1:8080`）、HTML 站；
  读取列表字段；重复建同名被拒；proxy upstream 带 `http://` 被拒；未上线类型被拒；
  配置里有 WAF include；宿主 nginx 零触碰。断言约 12 条。
- 不变量：**WAF include 不许丢**（`coverage.protected` 里能看到新建的站）。

## 可改文件

```
crates/sites/src/{lib.rs,spec.rs,generate.rs,validate.rs}
crates/playbook/src/{actions.rs,builtin.rs,guard.rs}
crates/playbook/playbooks/site_create.yaml
crates/server/src/{routes_site.rs,routes_playbook.rs（只改内置剧本数断言）}
scripts/smoke-agent.py（只加第 20 段与剧本数断言）
docs/ADR-017-站点类型与HTTPS.md（本期实现范围一段）
```

不碰 `web-next/**`、旧前端、其它 crate。

## 回复里说明

- 生成器的三种配置（贴黄金文件片段）；WAF include 的位置与测试
- zaobot-meta 的读回与手写配置的推断规则
- `site_write` 预演与真跑的差异；回滚顺序
- php-versions 的来源与非 root 行为
- 测试数、check 总数、新增冒烟段的 PASS/FAIL
- 未验证项、需要裁决的事