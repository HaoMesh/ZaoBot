# ADR-056：第三方 Docker 仓库登录

- 状态：**已采纳**（2026-12-09，用户要求支持第三方仓库并移除未上线的线上镜像）
- 关联：ADR-015（容器管理）、ADR-026（再认证）、ADR-044（主密钥）

## 1. 背景

「线上镜像」页是未上线占位；「仓库」页只读显示 registry-mirrors。用户需要登录
第三方 Registry 以拉取私有镜像，但不应把仓库凭据与 App Store 绑定，也不应写
`daemon.json`。

## 2. 决策

### 2.1 移除线上镜像

- 删除「线上镜像」页签；旧链接 `?tab=images-remote` 归一到本地镜像。
- 顶部「拉取镜像」保留：按镜像引用拉取，已登录仓库的凭据由 Docker 自动使用。
- 不做外部 Registry 搜索/浏览，避免 SSRF、速率限制与凭据泄露面。

### 2.2 仓库登录

schema **v20** 新增：

```sql
docker_registries(id, host UNIQUE, username, password_enc, created_at, updated_at)
```

- `host` 只接受 `host[:port]`（小写字母/数字/点/连字符，端口 1–65535），拒绝
  scheme、路径、空格、`@`、控制字符；
- `POST /api/registries`：host/username/password 校验 → 当前密码再认证
  （`registry.login`）→ `docker login <host> --username <user> --password-stdin`
  （密码只走 stdin）→ 成功后用 `MasterKey` 加密入库 → 审计 `registry_login`；
- `PUT /api/registries/{id}`：更新用户名/密码（密码留空保留旧值），重新 login；
- `POST /api/registries/{id}/logout`：当前密码再认证 → `docker logout <host>`
  → 删除行；logout 失败保留行并报错；
- 列表只返回 host/username/时间，永不返回密文/明文；
- 主密钥轮换会把 `docker_registries.password_enc` 一并重加密（R-27）。

### 2.3 与 App Store 的关系

不耦合。App Store 继续使用固定镜像/mirror；仓库登录只影响 `docker pull`
（以及应用 compose 中引用私有镜像时的拉取）。未来若要私有应用镜像，再在
manifest 层单独设计。

## 3. 安全边界

- 凭据只经 stdin 交给 `docker login`，不进 argv/env/日志/审计/响应；
- ZaoBot 数据库存主密钥加密副本，Docker 自己还会写 `~/.docker/config.json`
  （root 0600）；删除/退出登录会调用 `docker logout` 并删 ZaoBot 行；
- 所有写操作要求当前密码；API Key 不能访问仓库管理路径；
- 不写 `daemon.json`、不改 registry-mirrors、不提供任意 docker 参数；
- 错误信息会脱敏、截断；不把 Docker 的完整输出回显。

## 4. 后果

- 用户可以添加/编辑/退出第三方 Registry，并用其拉取私有镜像；
- 线上镜像占位页移除，入口更清晰；
- Docker 配置与 ZaoBot 数据库各有一份凭据状态，外部修改 Docker config 时
  ZaoBot 列表可能过期；以实际 `docker login` 状态为准。

## 5. 测试

- host/username/password 校验、未知字段拒绝、当前密码再认证；
- `docker login` 固定 argv、密码只在 stdin、不落审计/响应；
- 登录失败不写库/保留旧行；更新留空密码保留；logout 失败保留行；
- schema v20 迁移与加解密 roundtrip；主密钥轮换覆盖该表；
- 前端：添加/编辑/退出、校验、密码不出现在 DOM/URL/toast、线上镜像旧链接归一。
