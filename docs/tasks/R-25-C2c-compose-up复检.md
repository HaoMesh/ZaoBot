# R-25 C2c 之一：compose_up / compose_pull on-disk 复检（设计先行）

> **状态（2026-11-27）：C2c 三块已随 1.3.2 上线**（文件页敏感写、compose on-disk 复检、引擎敏感宿主写拒绝，
> 含软链 P0/P1 修复）。R-25a 设计、R-25b 实施、R-25b-fix 修复、独立复验、L3（`dist/verify/r-25c/`）与生产部署
> （`dist/verify/r-25d/`）均完成；生产 **1.3.2**。发布说明保留残余，不声称无法提权。
> P0：`is_sensitive_host_path` 在父目录软链/悬空叶子时退回词法；`symlink /tmp/x -> /etc` + `file_write /tmp/x/cron.d/new`、
> 悬空软链 + `file_restore` 可写穿。P1：`<data_dir>/nginx` 白名单内软链 + `file_restore` 覆盖 `/etc/nginx/nginx.conf`。
> 修复：文件线 helper 解析最近存在祖先/悬空叶子目标；playbook 所有 written_paths 拒绝软链祖先/叶子、`file_restore`
> 拒绝软链目标/备份、`symlink` 目标敏感拒绝、白名单内解析校验；三条端到端回归（临时 fake_etc，不写宿主）。
> 文件线 API：`resolve_for_write(path)`、`symlink_ancestor_or_leaf(path)`、`is_sensitive_host_path` 改用解析结果、
> `needs_reauth` 同一解析；**已落地**（files 132/0、server files 70/0）。playbook 侧切换中：written_paths 全量
> `symlink_ancestor_or_leaf` 拒绝、白名单内 resolve+敏感、file_restore 目标/备份、symlink 目标敏感；三条真实回归。
> **R-25b-fix 完成**（playbook 487/0、server 857/0、files 132/0、clippy 通过）；文件线已修 `policy.rs` 四处格式
> （FMT_OK，files 132/0）。**独立重验进行中**，通过后文件线 review，再进入 1.3.2 L3。生产 1.3.1。
> 目标：文件页可先写恶意 compose 到 `<data_dir>/compose/<project>/compose.yaml`，再调用 `compose_up` 启动；
> C2b 的 A 校验只覆盖 `compose_apply` 的新内容。需在 `compose_up`/`compose_pull` 对 **on-disk 文件**复检。

## 设计问题

1. 现有 `compose_up`/`compose_pull` 动作参数与执行路径；能否取到项目目录与已存在的 compose/.env 内容；
   `check_untrusted_compose` 是否可直接复用（`project_root`、`env_content`、env_file 读取）。
2. **迁移策略**（现有合法项目可能含 host 网络/宿主 bind）：
   - A 立即阻断：安全最强，但升级后可能让既有项目无法启动；
   - B 先警告后阻断：需要状态/审计/UI 提示，何时翻转；
   - C 密码例外：阻断时要求当前密码（复用 C2b `require_reauth`），但密码门不能替代内容校验（知道密码仍可 privileged）；
   - D 只告警不阻断：不推荐，等于没修。
   给出推荐与理由。
3. 复检时机：`compose_up` 每次、`compose_pull` 是否也需要（pull 不启动但可拉恶意镜像/配置？）；`compose_down` 不检。
4. 错误形状/审计：失败报告不回显 compose/env 内容；审计 action/detail；前端显示（容器页/应用页）。
5. 测试：恶意 on-disk compose（privileged/host/root bind/docker.sock）在 up 前被拒且不执行 docker；普通项目通过；
   既有项目迁移（告警/密码例外）行为；`compose_pull` 策略；不伪造。
6. 风险/回滚：误杀、迁移成本、是否需要 `ZAOBOT_ALLOW_UNSAFE_COMPOSE` 逃生阀（若有，必须审计+文档+默认关闭）。

## 输出

- 证据 `dist/r25a-*.log`；**不写 `.md`**；完整设计正文放最终消息，规划者转存 `dist/verify/r-25a/report.md`。
- 只读；不改代码、不构建、不部署、不碰生产。