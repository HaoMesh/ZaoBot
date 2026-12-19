# ADR-032：Nginx 整机管理、配置校验与卸载

- 状态：已采纳
- 日期：2026-12-01
- 关联：ADR-007（环境接管）、ADR-021（受限包安装）、ADR-025（受控运行时）、ADR-031（直接执行）

## 背景

系统应用列表只能安装 Nginx，安装后只有「服务控制」跳到通用服务页；用户无法在应用内：

- 看/改主配置与站点配置；
- 看负载与错误日志；
- 调整常见性能参数；
- 卸载 Nginx（安装配方此前严格「只装不删」）。

用户明确要求支持卸载删除，并参考常见运维面板的多标签 Nginx 管理（服务 / 配置文件 /
版本 / 负载 / 性能 / 错误日志）。

## 决策

### 1. 应用详情里的「管理 Nginx」

Nginx 的系统应用详情打开专用 `NginxManageDialog`，包含：

| 标签 | 内容 | 写操作 |
|---|---|---|
| 服务 | 状态、PID、启动时间；启动/停止/重启/重载/开机自启 | 走既有 `service_*` 剧本与确认门 |
| 配置文件 | 主配置、`conf.d`、宿主站点、ZaoBot 站点；文本编辑 | `PUT /api/nginx/config` |
| 性能调整 | `worker_processes`、`worker_connections`、`keepalive_timeout`、`gzip`、`gzip_min_length`、`gzip_comp_level`、`client_max_body_size`、`server_names_hash_bucket_size`、`client_header_buffer_size`、`client_body_buffer_size` | 替换已有指令；缺失项按上下文插入，保存时统一校验 |
| 负载状态 | master/worker、CPU、内存、80/443 已建立连接 | 只读 `ps` / `ss` |
| 错误日志 | 主配置 `error_log`（限制在 `/var/log`、`/www` 或数据目录）尾部 200 行 | 只读 |
| 版本 | 当前版本、当前安装包、发行版仓库版本列表 | Debian/Ubuntu 可在 apt 源已有版本间切换；RHEL 只读 |

### 2. 配置写入口必须「备份 → 写 → nginx -t → 失败回滚 → 可选 reload」

`PUT /api/nginx/config`：

1. 路径必须落在探测得到的配置根、`sites-available/sites-enabled` 或 ZaoBot 站点目录，
   canonicalize 后仍在根内；拒绝任意绝对路径。
2. 复用文件页的宿主配置再认证（`X-ZaoBot-Reauth`）与备份机制；
3. 写入后执行 `nginx -t`；失败自动写回旧内容，不执行 reload；
4. 通过后按请求 `reload` 执行 `systemctl reload nginx`，失败在响应里警告（配置已保存）；
5. 审计 `nginx_config_write`；内容不写审计。

性能调整复用同一写入口，不另开一条绕过校验的路径。

### 3. 卸载运行环境：停止/禁用 → 移除包或托管目录，不 purge

新增内置剧本 `runtime_remove`（动作 `runtime_remove`），当前覆盖：

- **Nginx**：停止/禁用 `nginx`，`apt-get remove -y nginx nginx-common nginx-core`
  或 `dnf remove -y nginx`；保留 `/etc/nginx`、网站文件、证书与数据库。
- **Docker**：停止/禁用 `docker`，先查已安装包，再只移除 Docker 引擎候选包
  （`docker.io` / `docker-cli` / compose 插件 / `docker-ce` 等）；保留
  `/var/lib/docker` 的镜像、容器、卷与网络。
- **PHP**：按版本移除 Debian/Ubuntu 的 `php<version>-*` 包，例如 `php8.3-cli`、
  `php8.3-fpm` 及已装扩展；保留 `/etc/php/<version>` 与站点数据。RHEL 包名不带
  版本前缀，暂不支持按版本卸载。
- **Node**：删除面板托管的 `runtimes/node/<version>` 目录；保留站点文件与数据库。

全部：`danger: true` + `reauth: true`；界面要求逐字输入 runtime（`nginx` / `docker` /
`php` / `node`）并再次验证当前密码；只执行 `remove`，不执行 `purge` / `autoremove`。
PHP/Node 必须指定版本，避免一次删掉所有版本。

这修订了 ADR-021「只装不删」的绝对表述：**安装配方仍只装不删；卸载是独立、显式、
可审计的动作**。

### 4. 版本切换只使用发行版仓库

`GET /api/nginx/versions` 只列当前 apt 源里已有的 `nginx` 版本（Debian/Ubuntu）；
`nginx_version_switch` 用固定的 `apt-get install -y --no-install-recommends
--allow-downgrades nginx=<version>` 安装用户从列表选中的版本，随后 `nginx -t` 与
`systemctl restart nginx`。版本字符串只允许字母、数字与 `. + : ~ _ -`，不拼 shell。
不添加第三方仓库，不 purge/autoremove；配置与站点文件保留。

## 后果

- Nginx 从「只能装」变成可管理、可在发行版版本间切换；配置保存有真实的语法校验与回滚。
- Docker/PHP/Node 也能显式卸载；卸载不会删除数据目录、站点文件或配置，但会立即停止
  对应服务/容器，确认文案必须说清楚。
- 错误日志只读且限制路径，避免变成任意文件读取接口。
- 引入第三方 Nginx 仓库仍是独立产品决策，不在本 ADR；RHEL 版本切换保持只读。
