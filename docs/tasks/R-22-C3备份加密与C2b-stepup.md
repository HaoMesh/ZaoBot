# R-22 安全收尾：C3 备份加密 + C2b 危险剧本 step-up（设计先行）

> 用户 2026-11-25：「按照你推荐顺序自动推进」。推荐顺序：**C3 备份加密 → C2b 危险剧本 step-up**。
> 生产当前 1.2.0（已上线）；本任务先做**只读设计审计**（R-22a/R-22b），设计经文件线 review 后再实施；
> C3 计划独立版本（1.3.0），C2b 随后；两者不混入已上线的 1.2.0。
>
> **状态（2026-11-26）：C3 实施完成（版本元数据已升 1.3.0；未构建发布包、未部署），已发文件线 review；
> 通过后走 1.3.0 L3 并部署，之后实施 C2b 1.3.1。** 报告 `dist/verify/r-22c/report.md`。
> C2b 最终规则表已通过文件线确认（含 `$$` 正反例、路由扫描红-绿验证两点实施要求）。
>
> **C2b 最终确认（2026-11-26）**：规则表通过。实施不得丢：① `$$` 转义不误杀要有正反例（`$${PRIV}` 通过、
> `${PRIV}` 拒绝）；② 路由扫描的合成新入口测试必须**真的让测试失败**（做一次红-绿验证），不能只断言 allowlist 字符串。
> 等 C3 1.3.0 完成后再实施 1.3.1；34 清单/site_restore/C2c 不变。
>
> **文件线 C3 实施硬约束**：全仓 grep `zaobot backup`/backup 调用并同版适配（不得让发布流水线静默失败）；加密流式写临时文件、
> 成功后 rename；解密先写 0600 临时文件并验 tag/trailer/SHA，再校验 MANIFEST/schema，最后原子替换；失败不产生半成品、
> 不覆盖现有数据目录；口令文件拒绝 group/world 可读与非常规文件；头部 m/t/p/salt/nonce 严格校验/clamp；STREAM 分块 ≤1 MiB、
> trailer 总长与文件大小一致；只覆盖 `zaobot backup`（停服 data tar/手工 tar/install.sh 仍明文要写明）；1.2.0 不能读加密归档；
> `rpassword` 无 C/许可证/体积确认；`encrypted` 仅非权威提示，restore 以 magic 为准；测试补权限错误/缺失/空口令、
> `--plaintext` 与口令参数互斥、help 不可恢复、MANIFEST 一致、旧明文警告。
>
> **文件线 review（2026-11-26）**：其余 33 个同意；**`compose_apply` 必须处理**（任意 file_content + docker compose up
> 可 privileged/host pid/network/挂载 `/`/docker.sock 提权）：A 内容安全校验（推荐，写文件前拒绝 privileged/host
> network/pid/ipc/devices/build/docker.sock/根目录/敏感 bind，与 ADR-025 同源）或 B 移入 34；需评估并给建议。
> 另：文件页 `/api/files/write` 可改 cron/authorized_keys/nginx，C2b 拦不住——**不得声称“无法提权”**，列为残余风险并
> 给出 **C2c（文件页敏感路径写入再认证/白名单）** 候选；专用入口清单再核对并加**路由扫描测试**；评估 `site_restore`
> 是否纳入 step-up。
>
> **C2b 文件线确认（2026-11-26）**：A、34 清单、site_restore 不纳入、C2c 方向同意。A 规则补全：`env_file` 仅项目内；
> 拒绝 `device_cgroup_rules`；评估 `ipc/network_mode: service:`；bind 源 realpath 校验、宿主只读 allowlist 绝不含
> `/`、`/proc`、`/sys`、`/dev`、`/var/run`（含 docker.sock）、`/etc`、home；长语法 propagation/create_host_path 不放大权限；
> 命名卷拒绝 external/name/driver_opts、tmpfs 限 options、secrets/configs 仅项目内；插值拒绝列表含 compose 控制键
> （COMPOSE_FILE/PROJECT_NAME/PROFILES/DOCKER_HOST/COMPOSE_ENV_FILES）且 env 文件同类键过滤；失败报告不回显 env/敏感字段；
> 预演先 check；路由扫描覆盖未来危险直写入口；scheduler tick 跳过并记 skipped。

## C3 备份加密（R-22a 设计）

- 背景：`zaobot backup` 归档含 `master.key`、DB、证书私钥、TOTP secret、API Key，**当前不加密**；泄露 = 全量凭据。
- 目标：可选加密备份（`--encrypt`），`restore` 自动识别并解密；不改变默认明文行为；无 schema；不改运行中的 ZaoBot。
- 设计必须回答：
  1. **加密方案**：优先纯 Rust 依赖（如 `age` crate / `chacha20poly1305` + `argon2`），不依赖系统二进制；
     评估新增依赖/二进制体积/构建时间、密钥派生参数（Argon2id 内存/时间）、AEAD、nonce/salt、流式处理大文件。
  2. **口令来源**：交互式双次输入（不回显、不进 argv/env），自动化用 `--passphrase-file <0600 文件>`；
     **禁止**口令进 argv、env 值、日志、报告、审计 detail。
  3. **格式**：magic/version/kdf 参数/salt/nonce/密文/MAC；篡改/截断/错误口令明确失败，不产生半成品；
     解密临时文件 0600 且失败清理；旧明文备份兼容。
  4. **CLI/UX**：`zaobot backup --encrypt`、`zaobot restore <file>` 自动识别；帮助文本写明「口令丢失=不可恢复」；
     是否需要二次确认/交互提示。
  5. **测试**：加解密往返、错误/空口令、篡改、截断、0600、无明文残留、大文件流式、旧格式、恢复校验失败回滚。
  6. **风险/回滚**：口令丢失不可恢复、依赖体积、性能；默认关闭；可回退到明文。
  7. **版本建议**：独立版本（1.3.0？）与发布门禁（C3 只改 CLI + 依赖，需局部 CLI 测试 + 一次 L3 发布）。
- 文件：`crates/cli/src/backup.rs`、`main.rs`、`Cargo.toml/lock`（实施阶段）；设计阶段只读。
- 不改：ZaoBot server、前端、schema、生产。

## C2b 危险剧本 step-up（R-22b 设计）

- 背景：`POST /playbooks/{id}/run` 直连可执行 `firewall_disable`、`ssh_harden`、`ssh_key_add/remove` 等，
  **不要求 `confirm=true`、不要求密码**；`confirm` 只是客户端布尔。被盗会话一次请求即可改防火墙/SSH。
- 目标：危险剧本的**直接执行**与 draft 批准都要求当前密码（step-up），dry-run 不受影响；错误密码写
  `reauth_failed` 审计、不改状态、不计入登录锁定；响应不泄露用户存在。
- 设计必须回答：
  1. **危险剧本/动作清单**：按 playbook id/action 分类（firewall_*、ssh_*、fail2ban_*、waf_*、site_*?），
     哪些必须 step-up；给出精确清单与理由；非危险剧本保持现状。
  2. **API 形状**：`run` 请求新增 `password`（或短期 re-auth token）；draft approve 已有 `confirm`，是否也加 password；
     兼容旧客户端（无密码 → 400/403 明确）；审计 action/detail。
  3. **前端**：执行/批准对话框密码输入（type=password、不记忆、清空）、错误展示；dry-run 不弹密码。
  4. **测试**：无密码/错密码不执行、正确执行、dry-run 不需密码、审计不含口令、与 must-change/空闲会话交互。
  5. **风险/兼容**：自动化脚本需更新；是否提供 scoped token（暂不做）；回滚。
- 文件（实施阶段）：`crates/server/src/routes_playbooks.rs`/`routes_draft.rs`、`auth.rs`、前端 playbooks/drafts 页与测试；
  设计阶段只读。

## 红线

- 设计阶段只读、不改代码、不构建、不部署；不伪造；口令不进 argv/env/日志/报告。
- 两项实施均只跑局部测试，完成合并复验与文件线 review；C3 独立版本，C2b 随后，不与 1.2.0 混发。

## 文件线 review 硬点（2026-11-25，设计必须逐条回答）

### C3
- 不自写密码学：成熟 crate（age 或 chacha20poly1305+argon2）、依赖/体积/许可证/审计状态/C 依赖、Argon2 参数与最低版本。
- 口令绝不进 argv/env/日志：交互式 tty 或 0600 口令文件（路径可进 argv，内容不进）；非交互必须口令文件；失败不落明文。
- 容器格式：magic/version/salt/nonce/算法 id；AEAD 完整性；篡改/截断/错误口令明确失败且无部分明文；restore 自动识别加密/旧明文并警告。
- 作用域：只覆盖 `zaobot backup` 归档；安装/升级停服备份是否包含，若不包含须说明其仍为明文。
- 默认策略：建议默认加密（显式 `--plaintext` 才明文并警告），不破坏现有自动化；口令丢失=不可恢复；测试含 roundtrip/错口令/位翻转/截断/旧明文/0600/日志无口令。

### C2b
- 危险剧本清单**单一来源**（元数据/后端常量），前端从接口读；先给清单确认，防过宽/过窄（ssh/firewall/waf/db_drop）。
- 仅 dry-run 之外的真实执行与批准危险提案要求当前密码；预演不受影响；旧客户端明确 400/403 + hint，不静默降级。
- 再认证失败写审计、不增锁定、不记口令；与 must-change/空闲交互写清；密码只在请求体，不落 URL/DOM。
- 测试：危险/非危险、预演、批准、错误密码、must-change、旧客户端；前端提交后清空。
