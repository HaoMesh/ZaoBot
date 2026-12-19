# ADR-017 站点类型与 HTTPS

- 状态：已采纳（M16 之前）
- 日期：2026-11-19
- 关联：ADR-007（写入边界）、ADR-008（断言）、ADR-011（站点导入）、ADR-016（文件页）

## 背景

M7 的建站只做一件事：静态站的 `root + try_files`。真实的服务器上还有反代、PHP、跳转，
以及 HTTPS。没有 HTTPS 的站点页在 2026 年等于半个残废。

M16 把「一个 nginx server 块」变成有类型的站点对象：**静态 / 反代 / PHP / 跳转**，
每种有各自的表单项，HTTPS 是任何类型都能加的一层。

## 本期实现范围（B-01，2026-11-21）

ADR 的完整形态分两期落地。**B-01 只做无 HTTPS 的结构化站点**：

| 本期实现 | 说明 |
|---|---|
| `static` / `html` | 沿用 M7 的 `root + try_files`，生成器统一加 `location ~ /\. { deny all; }` |
| `php` | FastCGI；socket 缺省 `/run/php/php<version>-fpm.sock`，也接受回环 `127.0.0.1:9000` / `[::1]:9000` |
| `proxy` | `upstream` 只接受 **`host[:port]`**（域名 / IPv4 / 方括号 IPv6），不接受 scheme、路径、查询串，也不生成 `upstream` 块 |
| 未上线 | `java` / `node` / `go` / `python` / `other` 在枚举里保留，生成器返回「该站点类型尚未上线」 |
| HTTPS | `https` 字段只读占位，生成器不消费；因此也没有 80 → 443 的跳转块，ACME 与 WAF 的先后问题留到 HTTPS 任务 |

两处实现细节：

- **WAF include 写在承载内容的 server 块里**，位置在日志行之后、类型内容之前：
  `include <data_dir>/waf/server.conf;`。它与 `crates/server` 的覆盖扫描逐字一致；
  少了这一行，站点会出现在「未防护」清单里。
- 写配置走新动作 `site_write`（`site_create` 改调它，`site_apply` 用它做同名覆盖）。
  覆盖前备份为 `<path>.bak-zaobot-<unix>`；`site_apply` 刻意不声明文件回滚，
  备份路径留在报告里。PHP 版本下拉走 `GET /api/sites/php-versions`，数据来自
  `crates/discover` 的 PHP 探测；非 root 读不到 `/etc/php` 时返回空列表 + hint。

## 决策一：规格写在配置文件头，元数据跟着文件走

面板生成的每个站点配置，文件头是一行机器可读的注释：

```nginx
# zaobot-meta: {"v":1,"type":"proxy","domain":"app.example.com","root":"/srv/app",
#              "upstream":"http://127.0.0.1:3000","websocket":true,"https":false}
```

- 一行 JSON，前缀固定 `# zaobot-meta: `。解析时按行找前缀，不解析整份 nginx 语法
- **唯一事实来源是这份 JSON**，nginx 配置由它生成。界面上改站点 = 改 JSON → 重新生成文件，
  不是「在旧文件上打补丁」
- 为什么不进数据库：用户 `cp` 一个文件到另一台机器，站点规格跟着走；面板库丢了，
  规格还在文件里；卸载面板时删掉目录就干净。数据库里只留「纳管关系」（已有），不复制规格
- `v` 是规格版本，将来加字段（比如限流）时按 v 迁移；未知版本的文件按「外部/导入」处理，
  不强行解析
- 手改生成的文件会在下次保存时被覆盖——文件头注释里写明这一点

### 与「导入的站」的区别

`zaobot-meta` 缺失的配置，一律视为**外部配置**：只出现在列表里，能启用 / 停用 / 删除、
能在文件页编辑，但**没有结构化表单**。要结构化编辑，只能删除后重新建——v1.0 不做
「解析现有配置反推规格」，那种「尽力而为」的解析在 `include`、变量、多 server 块面前
必然给出错误的规格，而错误的规格会被下一次保存写进真实配置。

## 决策二：四种类型的生成规则

生成器是纯函数：`SiteSpec → String`。每种类型必须产出**能通过 `nginx -t` 的完整配置**。

### 静态 `static`

现有 `site_create` 的模板，加 HTTPS 支持。`root` 必须已存在（沿用 dir_stat 检查）。

### 反代 `proxy`

```nginx
server {
    listen 80;
    server_name app.example.com;

    location / {
        proxy_pass http://127.0.0.1:3000;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

- `upstream` 校验：`http://` 或 `https://` + host + 可选的 `:port` + 可选路径前缀，
  不含空白、`;`、`{}`、`$`。**含变量或上游组名（`mybackend`）的一律拒绝**——它们需要
  `upstream` 块，而本产品不生成 upstream 块（自定义上游走文件页或片段）
- `websocket: true` 时追加 `proxy_set_header Upgrade $http_upgrade;`
  与 `proxy_set_header Connection "upgrade";`
- `client_max_body_size`：可选，默认不写（nginx 默认 1m）。上传大文件的应用要显式设

### PHP `php`

```nginx
server {
    listen 80;
    server_name blog.example.com;
    root /var/www/blog;
    index index.php index.html;

    location / { try_files $uri $uri/ /index.php?$query_string; }

    location ~ \.php$ {
        include fastcgi_params;
        fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;
        fastcgi_pass unix:/run/php/php8.3-fpm.sock;
    }

    location ~ /\. { deny all; }
}
```

- `fastcgi_pass` 两种形态：`unix:/path/to.sock` 或 `127.0.0.1:9000`。socket 路径必须是
  绝对路径且以 `.sock` 结尾；host:port 形式只能是回环地址——把 PHP-FPM 开到公网网卡
  等于把执行器暴露出去
- `index.php` 的 `try_files ... /index.php?$query_string` 是通用型（Laravel/WordPress 都能跑）。
  WordPress 的 `location ~ /\.ht` 之类细节走片段
- 表单上给「PHP 版本」下拉：扫描 `/run/php/php*-fpm.sock` 与 `php-fpm{8.1,8.2,8.3,8.4}` 服务，
  列出实际存在的。扫不到就要求手填 socket 路径

### 跳转 `redirect`

```nginx
server {
    listen 80;
    server_name old.example.com;
    return 301 https://new.example.com$request_uri;
}
```

- `to` 是一个 URL；`status` 是 301 或 302。面板不跟着路径走：原样返回
- 默认 301（永久）。表单说明「301 会被浏览器记住，选错了很难撤销」

## 决策三：HTTPS 是每个站点上加的一层

`https` 字段三种状态：

| 值 | 含义 |
|---|---|
| `false` | 纯 HTTP |
| `{"source":"upload","cert_id":"c_xxx"}` | 用证书库里的（上传或 ACME 签发的）文件 |
| `{"source":"path","cert":"/etc/…/fullchain.pem","key":"/etc/…/privkey.pem"}` | 引用宿主已有文件，不改不复制 |

生成的配置：

```nginx
server {
    listen 443 ssl;
    http2 on;                     # nginx ≥ 1.25.1
    server_name app.example.com;
    ssl_certificate     <cert>;
    ssl_certificate_key <key>;
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_session_cache shared:SSL:10m;
    ssl_session_timeout 1d;
    ssl_prefer_server_ciphers off;
    …站点内容…
}

server {
    listen 80;
    server_name app.example.com;

    # ACME 验证入口永远留在 HTTP 上，否则证书到期前的续签会失败
    location /.well-known/acme-challenge/ { root <acme-webroot>; }

    location / { return 301 https://$host$request_uri; }
}
```

要点：

- **http2 的写法随版本变**：nginx 1.25.1 起是独立指令 `http2 on;`，之前是
  `listen 443 ssl http2;`。生成器接收「nginx 版本」参数（启动时从 `nginx -v` 缓存），
  按版本选写法。写错了 nginx 启动会报「unknown directive」
- HSTS **默认不开**。它是一个开关，勾选时写 `Strict-Transport-Security: max-age=31536000`，
  并有说明「开启后浏览器会在一年内拒绝该域名的 HTTP 访问，只有确认全站 HTTPS 后再开」
- 默认不写 `ssl_ciphers`（用 nginx/OpenSSL 的默认套件），不写 OCSP stapling
  （依赖 `ssl_trusted_certificate` 配置，容易配错导致握手变慢）。这些是「可加但不必加」，
  走自定义片段

## 决策四：证书库

三类证书，统一放在证书库里展示：

| 来源 | 存储 | 续期 |
|---|---|---|
| 上传 | `<data_dir>/certs/<id>/fullchain.pem` + `privkey.pem`（0600） | 手动的，到期前页面提醒 |
| ACME（certbot） | certbot 自己的 `/etc/letsencrypt/live/<domain>/`，面板**只引用路径** | certbot 的 systemd timer，面板不接管 |
| 宿主已有 | 只存路径引用 | 外部管理 |

**上传的证书私钥绝不回显**，界面只显示指纹（SHA-256）与到期时间。上传时校验：
私钥与证书公钥配对（比较 pubkey 派生）、证书链顺序（`openssl verify` 失败时警告但仍允许保存——
自签证书本来就不通过）。

### ACME 走 certbot，走 webroot

- 面板不实现 ACME 协议。`certbot certonly --webroot -w <站点 webroot> -d <域名> --non-interactive`
  由剧本动作执行（新动作 `certbot_issue`，`certbot_renew` 已有）
- webroot 指到该站点的 `root`（静态站）或面板自己的 ACME 目录（反代/PHP 站，配置里已留
  `/.well-known/acme-challenge/` 的 location）
- 域名必须是本机实际提供的站点的 `server_name`，否则签发必然失败——表单只允许从站点里选
- **不接管 certbot 的续期 timer**。certbot 装完自带 `certbot.timer`，它续它的；
  面板的「现在续期」按钮只是跑 `certbot renew --cert-name <domain>`。
  两个都跑也不会坏事（certbot 有锁）
- 通配符 / DNS-01 明确不做（需要 DNS API 凭证，每个厂商一套，v1.0 不碰）

## 决策五：保存是一个剧本，不是一个文件写

所有站点的创建 / 修改走 `site_apply` 剧本，步骤固定：

```
1. 写配置到 <site_root>/sites-available/<domain>.conf        rollback: unlink
2. 启用（如需）建软链 sites-enabled/<domain>.conf             rollback: unlink
3. nginx_test（走默认主配置）                                失败 → 引擎逆序回滚
4. nginx_reload
5. require_path · expect=symlink · origin=output（启用的站才做）
```

与 `site_create` 的既有结构一致。写入前若目标已存在，先备份到
`<data_dir>/backups/sites/<domain>-<时间戳>.conf`（最近 10 份），
与 ADR-016 的宿主配置备份同一原则。

**停用不删配置**：停用只删 `sites-enabled` 的软链（现有 `site_disable`），
配置留在 `sites-available`，随时可以再启用。删除两个都删。

## 决策六：域名冲突与多站共存

- 新建 / 修改时，若 `server_name` 与**面板管理的另一个站点**完全相同 → 拒绝，
  指出是哪个站。不检查与新导入的外部站、与宿主 `/etc/nginx` 里手写站的冲突——
  那些不归面板管，检查了也拦不住用户在别处加
- 同一站点多个域名：`server_names` 是数组，第一个是主域名（证书按主域名签）。
  M16 的表单先支持「主域名 + 附加域名」，证书只按主域名
- 监听端口冲突不阻止（nginx 允许多个 server 监听同一端口，按 server_name 分流）。
  只有 `default_server` 冲突才是真冲突——本产品不生成 `default_server`

## 决策七：日志与片段

- 站点日志固定在 `<site_root>/logs/<domain>.access.log` 与 `.error.log`，沿用 M7 的选择
  （不往 `/var/log/nginx` 里掺东西）
- 日志页给最近 200 行（走文件读的有界读），不做实时跟踪（同 ADR-016 的结论）
- 自定义片段：`<site_root>/snippets/<name>.conf`，站点规格里 `snippets: ["proxy-headers"]`,
  生成时在 server 块内 `include <site_root>/snippets/<name>.conf;`。
  片段内容在界面上编辑（就是普通文件的编辑），但**保存片段不会自动重载 nginx**——
  片段可能被多个站引用，重载是站点操作。页面上提示「已有多站点引用此片段」

## 拒绝的功能

| 不做 | 理由 |
|---|---|
| Apache / Caddy 站点 | v1.0 只做 nginx（ADR 里已定） |
| 通配符证书 / DNS-01 | 需要每家 DNS 厂商的 API 集成 |
| 生成 `upstream` 块（负载均衡） | 四层要素（算法、健康检查、keepalive）一套 UI，v1.0 不做；要的人写片段 |
| 图形化编辑任意 nginx 配置 | 结构化表单只覆盖四种类型；其余走文件页（ADR-016） |
| 自动把 HTTP 站升级到 HTTPS | 证书没签下来之前的跳转配置会把站打死。升级是一个显式动作 |
| 导入站的规格反推 | 决策一 |
| 站点克隆 / 模板 | 有价值但排不进 v1.0 |

## 后果

- `crates/sites` 扩展：`SiteSpec`（serde）+ `generate(spec, nginx_version) -> String` +
  从文件头解析 `zaobot-meta`。生成器是纯函数，测试全部不需要 nginx
- `parse_conf` 保持现状（它是给外部配置用的），规格解析是另一条路径，不共用解析器——
  一个读别人的 nginx 配置，一个读自己的 JSON 头，职责不同
- 新剧本动作：`certbot_issue`、`site_backup`（M16-06）。`file_write` / `symlink` /
  `nginx_test` / `nginx_reload` 复用
- 冒烟：假 nginx 沙箱里跑四种类型的生成 + 真实 `nginx -t`（如果有真 nginx）；
  ACME 用 Pebble 沙箱（M16-08），不碰 Let's Encrypt 的生产端点

## 落地记录（2026-11-22，M16-03~06 / M16-04b / 0.8.0）

- **证书库（v12）**：`certificates` 表（id / name / domain / source / cert_path / key_path /
  not_after / fingerprint / created_at）；`source=upload` 的文件在
  `<数据目录>/certs/<id>/`（fullchain.pem + privkey.pem 0600），`path` / `acme` 只存引用。
  上传接口只回指纹与到期时间，私钥不回显；列表带 `in_use_by`（扫 `zaobot-meta`）、
  `missing`、`usable`，每小时维护刷新到期信息。删除使用中的证书先要求解绑。
- **HTTPS 生成**：`SiteSpec.https` 落地为强类型 `Https::Files { cert, key, hsts }`；
  生成器接收 `nginx_version` 与 `acme_webroot`。所有站点（含纯 HTTP）的 80 块都写
  `location /.well-known/acme-challenge/ { root <site_root>/acme; }`；开启 HTTPS 时生成
  独立的 80 跳转块（301 到 https）与 443 TLS 块（TLSv1.2/1.3、session cache/timeout、
  `ssl_prefer_server_ciphers off`），**http2 按版本分支**：nginx ≥ 1.25.1 用
  `http2 on;`，否则用 `listen 443 ssl http2;`（探测失败也按旧写法）。
  **HSTS 默认关闭**，勾选才写 `Strict-Transport-Security: max-age=31536000`。
- **ACME**：`POST /api/certs/acme` 通过内置 `cert_issue` 剧本执行
  `certbot certonly --webroot -w <site_root>/acme -d <domain>`；成功后在
  `<config_dir>/live/<domain>/`（默认 `/etc/letsencrypt/live`）读 fullchain/privkey 并入库
  `source=acme`；`certbot_renew --check-only` 对应 dry-run。**不接管 certbot.timer**。
  端点可选 `server` / `ca_bundle` / `config_dir`，`certbot_issue` 还可选
  `config_dir` / `work_dir` / `logs_dir`；**不传时生产行为与原来一致**，这三个参数只为
  沙箱（Pebble）与自建 CA 提供可测性。`cert_name` 禁止前导 `-`（防被 certbot 当选项）。
- **日志 / 片段 / 备份**：站点日志固定 `<site_root>/logs/<domain>.{access,error}.log`；
  尾读上限 512 KB、默认 200 行/上限 2000，清空需输入域名；每小时维护把 >50 MB 的日志
  覆盖为 `.1` 再建空 `.log`（不 reload，旧 inode 继续写 `.1`，不丢数据，记 backlog）。
  片段 `<site_root>/snippets/<name>.conf` 在 WAF include 之后、类型内容之前 include；
  `used_by` 扫 `zaobot-meta`，被引用删除 400，单片段 64 KB。站点备份落在
  `<data_dir>/backups/sites/<domain>-<时间戳>.tar.gz`，每站保留 10 份（含 pre-restore）；
  tar 内为相对路径，恢复拒绝绝对路径与 `..`，顺序为解压 → `nginx_test` → `nginx_reload`。
- **未决 / backlog**：443 固定端口，不支持自定义 `listen` 端口 + HTTPS；未写
  `listen [::]:443`（无 IPv6）；`cert_issue` 由 Agent 直接 propose 时没有「域名必须是
  面板站点」的动作层二次校验（HTTP 端点会校验）；证书 `days_left` 整数除法对不足 24h
  显示 0；片段被引用时只拦删除，不改名；日志轮转不自动 reload 站点。

## 未决

- 站点备份的恢复（M16-06）：备份是 tar（配置 + meta + 片段），恢复时若同名站已存在，
  先备份当前再覆盖，与决策五一致
- 多域名与证书的对应关系（一张证书多 SAN）：M16 只按主域名签发，多域名的证书需求
  等真实用户反馈
