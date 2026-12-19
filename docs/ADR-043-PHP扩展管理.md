# ADR-043：PHP 扩展管理（固定目录 + 受控 playbook）

- 状态：**已采纳**（2026-12-08，用户要求补齐 PHP 扩展管理）
- 关联：ADR-021（受控运行时安装）、ADR-025（运行时/应用商店）、ADR-026（写操作再认证）、
  ADR-042（计划任务，不适用于本 ADR 的写入口）

## 1. 背景

1.10.21 已有 PHP 扩展**只读**视图：固定 argv 跑 `php<version> -m` / `--ini`，
展示 CLI 已加载模块与 ini 路径；页面明确不提供启用/停用/安装。用户要求补齐
PHP 扩展管理。

直接开放 `apt/dnf` 包名或 `phpenmod` 模块名输入，会把面板变成任意包安装器；
PECL/远程脚本更不可接受。扩展管理必须复用 ADR-026 的写操作边界：固定配方、
再认证、dry-run、审计、报告、可回滚或可逆。

## 2. 决策

### 2.1 只管理固定目录中的发行版扩展

新增 `runtimes::PHP_EXTENSION_CATALOG`（代码内置表），每个条目包含：

```
id（稳定标识）、label、package（php<version>-<suffix> 的 suffix）、
modules（phpenmod/phpdismod 要操作的全部 ini 模块名）、probes（php -m 中可接受的模块名）
```

首批目录（Debian/Ubuntu 包名均带 PHP 版本前缀）：

| id | label | package suffix | modules | probes |
|---|---|---|---|---|
| `bcmath` | BCMath | `bcmath` | `bcmath` | bcmath |
| `curl` | cURL | `curl` | `curl` | curl |
| `gd` | GD | `gd` | `gd` | gd |
| `intl` | Intl | `intl` | `intl` | intl |
| `mbstring` | Multibyte String | `mbstring` | `mbstring` | mbstring |
| `mysql` | MySQL (mysqli / PDO MySQL) | `mysql` | `mysqli`, `pdo_mysql` | mysqli, pdo_mysql |
| `opcache` | OPcache | `opcache` | `opcache` | Zend OPcache |
| `soap` | SOAP | `soap` | `soap` | soap |
| `xml` | XML (DOM / SimpleXML / XMLReader) | `xml` | `dom`, `simplexml`, `xml`, `xmlreader`, `xmlwriter` | dom, simplexml, xmlreader, xmlwriter, xml |
| `zip` | Zip | `zip` | `zip` | zip |

不接受任意包名、PECL、远程脚本或额外仓库。SURY 多版本安装的 PHP 使用同一组
`php<version>-*` 包名；面板不在此流程中添加仓库。

### 2.2 写入口：内置 playbook `php_extension`

新增内置剧本 `php_extension`（`danger: true`、`reauth: true`）：

```
params: op(install|enable|disable|remove), version, extension, confirm
action: php_extension
```

动作层再次校验 op / version / extension / confirm，并使用固定 argv：

| op | 命令（Debian/Ubuntu） | 说明 |
|---|---|---|
| `install` | `apt-get install -y --no-install-recommends php<v>-<pkg>` | 不装推荐包，不 update，不加仓库 |
| `enable` | `phpenmod -v <v> <modules...>` | 逆操作 `disable` |
| `disable` | `phpdismod -v <v> <modules...>` | 可逆 |
| `remove` | `apt-get remove -y php<v>-<pkg>` | 不 purge、不 autoremove；需要逐字输入 extension |

- **RHEL 系**：首批只读。RHEL 的扩展随包启用、包名不带版本前缀，面板不猜测
  `/etc/php.d` 的启停语义；动作直接拒绝，UI 显示只读说明。
- **FPM**：操作成功后尝试 `systemctl reload php<v>-fpm`（可选；服务未运行只警告）；
  不自动 `enable --now`，避免改变用户的服务启用状态。
- **验证**：执行后跑 `php<v> -m`，按 probes 检查加载状态；包管理器/命令成功但
  模块未加载时只警告并提示检查 FPM/ini，不把一次成功的包安装判成失败。
- **remove**：必须 `confirm == extension`；这是防误删的第二道门槛。动作不做
  `autoremove`，保留 `/etc/php/<v>` 配置；依赖该扩展的站点/应用可能受影响，
  UI 明确提示。

### 2.3 只读目录接口

新增 `GET /api/runtimes/php/extension-catalog?version=8.2`（登录，只读）：

```
{
  version, family, supported, note,
  items: [{
    id, label, package, module, modules,
    installed: bool|null, enabled: bool|null,
    can_install, can_toggle, can_remove
  }]
}
```

- `installed`：Debian/Ubuntu 用 `dpkg-query -W -f=${Package}\n` 读已安装包名；
  RHEL 系首批只读，扩展包名不是版本化的 `php<v>-<suffix>`（常见 `php-<suffix>` /
  Remi 变体），接口返回 `installed: null` + 只读说明，不把版本化包名判成
  「未安装」；未知发行版不查询。读取失败一律为 `null`。
- `enabled`：`php<v> -m` 的加载状态；命令失败为 `null`。
- `module` 是展示字符串（多个 ini 用 ` / ` 连接），`modules` 是同一目录条目的
  实际 ini 模块名数组；前端只需展示 `module`。
- `supported=false`（RHEL/未知发行版）时所有 `can_*` 为 false，UI 只读。
- 现有 `GET /api/runtimes/php/extensions` 保持只读语义与测试不变；目录接口是独立
  的新端点，不把包查询混进旧接口。

### 2.4 前端

PHP 系统应用管理对话框的「扩展」页签从只读视图升级为：

- 保留已加载模块、Zend 模块、ini 路径和搜索；
- 增加「可管理扩展」列表，只展示目录条目，每项显示已安装/已启用状态与
  「安装 / 启用 / 停用 / 卸载」按钮；没有任意包名输入框；
- 操作走 `runs.dryThenRun('php_extension', params)`：先 dry-run，再全局当前密码
  再认证后执行；失败显示报告摘要并刷新；
- 卸载使用 `ConfirmDialog` 的逐字输入 extension；安装/启用/停用用普通确认；
- RHEL/未知发行版、`installed=null` 时按钮禁用并显示原因；
- 操作完成后同时刷新扩展只读视图与目录状态，不乐观更新。

### 2.5 审计与失败语义

- 创建/执行/失败/再认证失败均沿用 `playbook_run` / `reauth_*` 审计；
- dry-run 不执行命令、不需要密码；
- 单个动作失败即停止；不回滚包管理器已完成的步骤，报告列出已完成步骤与警告；
- `enable`/`disable` 可通过反向操作恢复；`install`/`remove` 的恢复由用户再次
  执行相反操作完成，不自动 purge。

## 3. 安全边界

- 只接受目录内的 id；包名由 `php<v>-<suffix>` 生成，不接受用户拼接的包名/路径；
- 版本只接受 `major.minor`（两位数字段），扩展只接受目录 id；
- 不执行 shell、不执行 PECL、不下载远程脚本、不添加仓库；
- 真实执行需要当前密码；`remove` 额外逐字确认；
- 不自动 `systemctl enable`、不 purge、不 autoremove；
- 只读接口固定 argv，失败返回空/未知状态而不是 500。

## 4. 后果

- Debian/Ubuntu 获得完整扩展安装/启用/停用/卸载；RHEL 首批只读，后续若要支持
  需单独 ADR（包名、`/etc/php.d`、FPM 单元差异）。
- 只覆盖目录中的常见扩展；`redis`/`imagick` 等第三方/仓库差异较大的扩展后续按
  同一模型扩充，需先确认各发行版包名与许可证。
- 包管理器失败可能是索引过期/仓库未配置；面板不自动 `apt-get update`，报告给出
  实际 stderr，用户可用受控运行时安装或宿主包管理处理。

## 5. 测试

- `runtimes`：目录固定、id 查找、多模块/探测匹配（含 `Zend OPcache`/`mysqli`）；
- action：四种 op 的固定 argv、dry-run、remove confirm、非法 op/version/extension、
  RHEL 拒绝、reload/verify 警告路径；
- route：目录接口的 installed/enabled/can_*、包查询失败为 null、RHEL/未知只读、
  非法 version 不执行命令、登录要求；旧 `php_extensions` 测试不回归；
- frontend：目录渲染、四种操作走 `php_extension` 的 dry+real、卸载逐字确认、
  RHEL/未知禁用、失败提示与刷新；现有只读模块视图测试更新。

## 6. 实测（2026-12-08，工作区，未发布）

- **Rust 全量**：`devbox.py check` **CHECK OK fmt clippy test=3275**（0 失败）。
- **聚焦**：`zaobot-playbook --filter php_extension` **11/0**、`--filter runtime` **47/0**、
  `--filter builtin` **52/0**、`action_table` **1/0**；`zaobot-server --filter
  php_extension` **15/0**、`--filter extension` **15/0**；两侧 clippy 通过。
- **前端**：92 个测试文件、**2265** 个用例通过；`npm run build`（tsc + vite）通过。
- **未验证**：真实宿主上的 `apt-get` / `phpenmod` / `phpdismod` / `php -m`、真实
  FPM reload、RHEL 真实包布局、离线包打包；**未部署**。测试服务器
  139.159.162.131 仍运行 1.10.23；真实生产地址未提供。
