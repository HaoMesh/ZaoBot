# R-24 C2b 危险剧本 step-up（1.3.1 实施）

> **状态（2026-11-26）：1.3.1 已上线**（R-24b 部署 1.3.0→1.3.1，文件线独立复核通过并宣布）。
> 后端 R-24b、前端 R-24c、R-24d 小修、R-24e 分层修复、R-24a L3 全部完成。数字：server 全量 840、
> appstore 80、playbook 447、core 169、CLI 67、前端全量 58/1432；check 2281、v2 58/1432×2、冒烟 790/0×2、
> 矩阵官方源六行、测试根 118/0、C2b 浏览器 61/0。包 6,420,321 B sha `2485c2bb…3339`；回退物
> `zaobot.bak-1.3.0` + 停服备份。报告 `dist/verify/r-24b|r-24c|r-24d|r-24-verify|r-24a|r-24b/report.md`。
> **生产保持 1.3.1；C2c 另排。**

## R-24a（1.3.1 L3，不部署）

- 版本 1.3.1（Cargo.toml/lock 14 个 zaobot-*）；build --fresh（记录 stripped ≤18,350,080 B）；check（记录实际，≥2223）；
  v2 ×2（记录实际 files/tests）；冒烟两轮有效（记录实际，smoke 已含 C2b 断言）；矩阵 1.3.1 vs 1.3.0 六行（Rocky 升级、
  `zaobot.bak-1.3.0`、原密码 200；源环境如实）；出包并核对 MANIFEST/sha。
- 测试根 1.3.0→1.3.1：升级/回滚/TLS/ZAOBOT_UI/clean URL；schema v16；**C3 备份加密回归**（加密备份→停服→restore，
  口令文件）；**C2b 交互**：危险剧本执行/批准（错误/正确密码、预演不弹密码）、WAF/证书密码取消零请求、危险定时警告、
  `compose_apply` 恶意内容拒绝/普通项目通过；**真实 Webhook/响应 400 不含口令**（检查响应/日志/审计）。
- 发布说明 1.3.1：C2b 内容、API 破坏性变更（password）、危险定时历史计划跳过、C2c 未含且不声称“无法提权”、
  C3 不变、LE 豁免原句；安装升级/检查清单/任务书补数字。**不部署**；包/测试根/矩阵发文件线 review 后 R-24b。

> 设计：`dist/verify/r-22b/report.md`（修订稿 3，文件线最终确认）。生产 1.3.0 已上线；本任务实现 C2b，
> 版本在 R-24a 打包时升 **1.3.1**（本阶段不改版本）。只跑局部测试，不部署。

## 范围

1. **单一来源**：`Playbook::requires_reauth() = danger || YAML reauth:true || step/rollback action ∈ ACTION_REAUTH`；
   前端只读接口返回的 `requires_reauth`。
2. **34 个 step-up 清单**（不含 compose_apply；site_restore 不纳入）：firewall 5、SSH 4、f2b 4、WAF 2、site_delete、
   db 5、container 7、app/runtime 4、cert 2（完整 id 见设计 §2）。
3. **compose_apply A 方案**：保留免密码，但新增写文件前内容安全校验 `check_untrusted_compose` + 只读动作
   `compose_check` 作为 compose_apply 第一步；预演也执行；失败不建目录/不写文件/不跑 docker；报告不回显 env/compose；
   `zaobot.compose_root` 缺失直接失败。规则见设计 §3（服务字段/命名空间/bind realpath+宿主只读 allowlist 黑名单/
   命名卷/tmpfs/secrets/configs/env_file/插值控制键）。**`$$` 转义正反例必须有测试**（`$${PRIV}` 通过、`${PRIV}` 拒绝）。
4. **API**：`POST /playbooks/{id}/run` 顶层 `password`（仅 requires_reauth && !dry_run）；`POST /drafts/{id}/approve`
   （danger 仍要 confirm，reauth 非 danger 只要求密码）；WAF `/waf/apply|disable|ban`、certs `/certs/acme|renew`
   加 `password`；危险剧本 schedule 创建/更新/立即执行 400 `reauth_not_schedulable`，tick 跳过并记 skipped。
   错误码：400 `reauth_required` / `reauth_failed` / `reauth_not_schedulable`；must-change 403、空闲 401 先于密码校验。
   `RunRequest.reauth: NotRequired|Verified` + `start_run` 不变量。
5. **审计/锁定**：错密码写 `reauth_failed`（detail 只 scope），不增登录锁定；成功审计不变；密码只在 body。
6. **路由扫描**：`crates/server/tests/start_run_allowlist.rs` 函数级 allowlist + 合成 `routes_waf::new_evil`/新文件
   必须**真红-绿**（先让测试失败一次再恢复），`Engine::run_with` 仅 `routes_playbook::run_body`；DB 插入历史危险
   schedule 后 tick 无 run、`skipped`、审计含原因、runner 0 次。
7. **前端**：`requires_reauth` 字段驱动；运行/批准对话框密码框（type=password、不记忆、提交清空、错误就地）；
   `createRuns` 中央 `ReauthDialog` 兜底（400 后带密码重试一次，dry 不弹）；WAF/证书页在改设置前弹密码；
   schedules 显示“需手动再认证”并禁用；密码不进 URL/state/缓存/日志。
8. **文档/冒烟**：ADR（危险分类/单源/豁免/定时）、安全说明/使用手册/安装升级/检查清单；`smoke-agent.py`
   所有 reauth 调用带密码 + 无密码/错密码/预演/危险定时负向 + compose 6 类恶意拒绝/正常。

## 测试

- 后端：清单精确 34/22、自定义分类、run/draft 无/错/对/预演/detach/非危险、WAF/certs 三态、schedule 拒绝/tick、
  不变量、must-change/空闲、哨兵不泄露；compose 规则全表拒绝/通过/`$$` 正反例/报告无 env；路由扫描红-绿。
- 前端：运行/批准密码框清空/错误、WAF/证书弹框、中央兜底、密码不进 URL、schedules 警告、旧 fixture 兼容。
- 命令：`devbox test -p zaobot-appstore`、`-p zaobot-playbook`、`-p zaobot-server --filter ...`、`-p zaobot-server`（回归）；
  前端 `vitest` 定向 + `tsc`。不跑全量 check/npm/冒烟/矩阵（留 R-24a L3）。

## 红线

- 不改 C3 备份加密、文件线文件、证书页签逻辑、CSP/clean URL；不部署；不伪造；口令不进 argv/env/日志/报告/审计；
  失败不静默降级；34/22 与 compose 规则以设计稿为准。


## R-24a 执行结果（2026-11-26，未部署）

- 版本：`Cargo.toml` workspace.package + `Cargo.lock` 14 个 `zaobot-*` 升 **1.3.1**（旧残留 0）。
- 构建：`build --fresh` **148.7s**，`zaobot 1.3.1`；stripped **15,177,184 B**
  `f28b8f7f…52db`（预算余 3,172,896 B）。`check` **CHECK OK test=2281**。
- 前端：R-24e 后重新 `npm ci/build/test` ×2，各 **58 files / 1432 tests 全过**；嵌入产物
  83/80 两轮逐文件一致，入口 **`index-BP_evU-P.js`**（348,615 B，`1b10ab66…4311`）。
  **R-24c 改了前端源码，必须重建嵌入产物；与 1.3.0 的 `index-BVvM-fCU.js` 不同**。
- 包：`zaobot_1.3.1_linux_amd64.tar.gz` **6,420,321 B**
  `2485c2bb…3339`；包内二进制 **15,177,184 B** `f28b8f7f…52db`；四文件/MANIFEST/
  SHA256SUMS/`sha256sum -c` 一致。
- 冒烟：两轮有效 **790/0**，26 段；首轮为验证脚本自身遗漏（截断删站
  danger:true 但两处直接 `api()` 未带 password），修正脚本后通过；另有一轮 M16
  `cert_issue` 4 个 Docker/Pebble 瞬态 FAIL，预拉镜像后重跑通过。失败轮均不计、产品未改。
- 矩阵：**六行全 OK（0 FAIL / 0 SKIP，官方 apt/dnf 源，未改镜像/未建派生镜像）**：
  Debian 12/13、Ubuntu 22.04/24.04、Rocky 9 干净安装/启动/health/登录/卸载零残留；
  Rocky 9 升级 1.3.0→1.3.1：`zaobot.bak-1.3.0`、原密码登录 200、数据保留（`dist/r24a-matrix-run1.log`、
  `dist/matrix/*.log`）。
- 测试根：1.3.0→1.3.1 **DRILL 53/0、TLS 19/0、CRYPTO 46/0**；schema v16 无迁移、
  master.key 不变、`zaobot.bak-1.3.0`、缺 sha/篡改拒绝、伪造 9.9.9 回滚、手动降级再恢复；
  clean URL/ETag/legacy rc=101/`--purge`；C3 加密备份→restore、旧明文警告、错口令不改数据。
- C2b 浏览器/真实交互：**61/0**（`dist/r24a-c2b-run1.log`）：site_delete 预演/无/错/对密码、
  草稿批准三态、WAF/证书取消零请求与 body password、危险定时、compose 恶意拒绝/正常 alpine、
  响应/SSE/报告/审计/日志无口令。
- 证据：`dist/r24a-*.log`、`dist/verify/r-24a/`、`dist/release/1.3.1/`。
- 未部署；生产仍 1.3.0。
