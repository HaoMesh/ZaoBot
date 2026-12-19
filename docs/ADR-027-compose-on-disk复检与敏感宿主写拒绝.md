# ADR-027 compose on-disk 复检与敏感宿主写拒绝（C2c，目标 1.3.2）

> 状态：已实施（R-25b + R-25b-fix，2026-11-26），**R-25c 已完成构建验证（2026-11-26），
> 待部署**；设计稿与复核见 `dist/verify/r-25a/report.md`、`dist/verify/r-25b/report.md`、
> `dist/verify/r-25b-fix/report.md`。上线前基线 1.3.1；**2026-11-27 已随 1.3.2 上线（R-25d）**。文件页敏感写（M15-08）是同一版
> 的另一层，见 `docs/tasks/M15-08-文件页敏感写入再认证.md`。
> 适用：`compose_up` / `compose_pull` / `app_start`、`compose_apply` 的
> 写后 pull/up、剧本回滚、`Ownership::check` 的全部写动作。

## 1. 背景：C2b 只检查了新内容

C2b 的 `compose_check` 是 `compose_apply` 的第一步，检查的是**本次请求**
的 compose 文本。文件页仍可以先把恶意 compose 写到
`<data_dir>/compose/<project>/compose.yaml` 或 `apps/<instance>/compose.yaml`，
再调用 `compose_up` / `compose_pull` / `app_start`。动作层只拼
`docker compose -f <file>`，不看文件内容；engine 只校验路径在 compose 根下。
于是磁盘上的旧文件完全绕过了 A 规则。

同时，自定义剧本与回滚可以调通用 `file_write` 写 `/etc/cron.d`、
`/etc/systemd`、`authorized_keys` 等**不属于任何组件配置根**的路径，直接
获得 root 持久化。写入边界原先只管「组件配置根」，对这些路径是自由区。

## 2. 决策一：A 立即阻断，不做逃生阀

与 1.3.1 的 compose A 规则一致：不提供 `ZAOBOT_ALLOW_UNSAFE_COMPOSE`，也不做
「先警告后阻断」或「输密码放行」。密码不是内容校验——知道密码的人仍可写
`privileged: true`；全局开关会让 C2c 在升级后一次失效。

受影响的项目在 `up` / `pull` / `app_start` 时安全失败，**`compose_down` 仍可用**：
坏项目必须能停服、修复或移出。错误给出要修改的文件与修复路径（`compose_apply`
/ `app_deploy mode=redeploy`）。

## 3. 决策二：复检时机

| 场景 | 预演 | 真跑 |
|---|---|---|
| `compose_up` / `compose_pull` | 文件已存在且本 run 未计划覆盖 → 检；否则推迟 | **每次检** |
| `compose_apply` 的 pull/up | 前序写入命中 → 推迟（第一步已检新内容） | **写盘后再检**（抓检查后被改盘） |
| `app_start` | 同上 | **每次检** |
| `app_deploy` 内置 manifest 的 up | 不检 | 不检（残余：模板受 A 校验，但执行与磁盘写入之间仍有 TOCTOU） |
| `compose_down` / `app_stop` / `app_destroy` | 不检 | 不检（停服/卸载通道） |

预演的推迟依据 engine 的 `planned_writes`：本 run 成功的 `file_write` /
`env_write` 的规范路径。真跑永远复检，不看这个集合。

## 4. 决策三：on-disk 检查器

新增 `crates/playbook/src/on_disk.rs`：

- `check_compose_on_disk(root, project, file, dry)`：根与文件 canonicalize，
  要求文件父目录 == `<compose 根>/<project>`；project 必须是单段名字。
- `check_app_on_disk(data_dir, app, instance, dry)`：`<data_dir>/apps` 与实例
  目录都必须 canonicalize 到数据目录之下，compose 文件名固定 `compose.yaml`。
- 读取：软链（`symlink_metadata`，不跟随）、非普通文件、>256 KB、非 UTF-8
  一律拒绝；`.env` 同规则。
- `.env` 与 env_file/label_file 过
  `zaobot_appstore::safety::check_env_control_keys`（COMPOSE_FILE/DOCKER_HOST
  等控制键只列键名，不回声值）；compose 内容交给
  `check_untrusted_compose`（与 C2b 同一份 A 规则）。
- 错误统一前缀 `compose 内容复检未通过：<第一处>。请修改 <file>（或 .env）
  后重试，或用 compose_apply / app_deploy mode=redeploy 重新部署；本次未执行
  docker。` **不含 compose / .env 内容或值。**

`appstore::check_env_file_refs` 的读盘路径同时补了读前 `symlink_metadata`：
非普通文件、软链、>64 KB 在读入前拒绝；原 `check_untrusted_compose` 的行为
不变，`check_env_control_keys` 成为公共入口。

## 5. 决策四：engine 主步骤与回滚

- 应用动作（`app_deploy` / `app_destroy` / `app_start` / `app_stop`）的
  `data_dir` 由 engine **强制覆盖**为 `zaobot.data_dir`；自定义剧本不能把
  实例指到任意目录再让 `app_start` 去读。
- `compose_up` / `compose_pull` 渲染并过 `validate_compose_args` 后，先跑
  on-disk 复检，再过写入边界，最后才 `execute_with`。拉取也会读配置/拉镜像，
  同样检查。
- 回滚原先直接 `execute_with`，能绕过上述全部边界。现在回滚走同一套
  preflight：强制 `data_dir`、compose 根校验、on-disk 复检（dry=false）、
  `written_paths` 写入边界。回滚失败记 `rollback_failed`，不会退回旧行为。
- 源码级不变量测试：非测试代码里 `Action::execute_with` 只允许 engine 主步骤
  与回滚两处。

## 6. 决策五：敏感宿主写拒绝（P0）

`Ownership::check` 在 zaobot 白名单之后、组件配置根之后、自由区之前增加一条
（R-25b-fix 后，软链检查先于白名单，见 6.1）：

```text
path ∈ zaobot_files::is_sensitive_host_path  → Denied {
    reason: DenyReason::SensitiveHost,
    message: "宿主敏感路径，面板剧本不直接写；请用对应安全动作"
}
```

- 清单只有一份，在 `crates/files/src/policy.rs`（文件页的 `needs_reauth` 与
  剧本写入边界共用），**不在 playbook 复制**。
- 顺序：zaobot 白名单优先（`/etc/nginx/conf.d/00-zaobot.conf`、zaobot site root
  仍允许）；已纳管组件的配置根保留原来的「由宿主管理」提示；敏感清单命中
  才用新文案。自由区 `/var/www`、`/srv`、`/tmp`、compose 根不误伤。
- **不是 reauth**：这是写入边界，不是登录再认证；不弹密码框、不写
  `reauth_failed`。被盗会话不能靠再输一次密码被放行到 `/etc/cron.d`。
- 覆盖 `written_paths` 的全部写动作（含 `file_write` / `env_write` /
  `include_*` / `site_write` / `file_restore` / app 目录）与**回滚**。

### 6.1 软链不绕过（R-25b-fix）

独立复验发现 `is_sensitive_host_path` 在叶子不存在时退回词法判断，父目录
软链因此能写穿；白名单又在敏感清单之前直接 `Allowed`。修复后：

- `Ownership::check` 在任何归属判断**之前**先查
  `zaobot_files::symlink_ancestor_or_leaf`（规则本体在文件线，经
  `crates/playbook/src/pathsafe.rs` 调用）：路径的任一祖先或叶子是软链
  （含悬空叶子）→ `SymlinkPath` 拒绝，文案「拒绝写入 <path>：路径包含软链，
  面板剧本不直接写；请改用安全动作」。**不是 reauth。**
- 白名单命中也同样查；白名单路径还必须 `resolve_for_write` 后仍落在白名单
  根里。`<data_dir>/nginx` 内正常文件放行；`x.conf -> /etc/nginx/nginx.conf`
  与「白名单根是软链」都拒绝。`/etc/nginx/conf.d/00-zaobot.conf` 正常路径
  （无软链）仍允许。
- `symlink` / `unlink` 的叶子就是被替换/删除的那条链接（`ln -sfn` 的幂等
  状态；`remove_file` 不跟随叶子），只查祖先；其余写动作用「祖先 + 叶子」。
  祖先软链会把操作引到别的目录，仍拒绝。
- `symlink` 动作的 `target` 不写盘，但会被后续写动作穿过：动作按解析后的
  真实落点过 `is_sensitive_host_path`（目标不存在时由 helper 按最近存在祖先
  解析），命中即拒绝建链。
- **`file_restore` 专项**：目标叶子是软链（悬空也算）、备份是软链/非普通
  文件、目标父目录与备份父目录 `canonicalize` 后不一致 → 拒绝；`copy` 前后
  各做一次 `symlink_metadata` 复核。它缩小 TOCTOU，**不是原子操作**。

## 7. 决策六：审计与 UI

- 报告：复检失败是步骤 `failed` / `rollback_failed`，默认/内置剧本
  （`on_error: Stop`）整次 run `failed`；自定义 `on_error: continue` 时 run 可
  为 ok，但失败步骤不会执行 docker。仍返回 200 + 报告（不新增 4xx）。
- 审计：`finalize` 扫描最终报告（steps + rollbacks），命中
  `compose_up|compose_pull|app_start` 且 error 以前缀开头时追加
  `compose_check_rejected`，detail 仅
  `playbook=… project=… file=… dry=…`（app_start 为
  `app=… instance=…`），**不含原因与内容**。
- 前端：`composeRepairHint(run)` 在报告对话框显示「需要手动修复…本次未执行
  docker」；有 `params.file` 时给 `/files?path=<父目录>` 链接。不弹密码框
  ——这不是 reauth。

## 8. 迁移与修复

既有项目若含 host 网络/宿主 bind/privileged、build/extends/include、
external/name 命名卷、项目外 env_file/configs/secrets、`.env` 控制键等，会在
升级后第一次 up/pull/app_start 失败：

1. 读报告里的修复提示，改 compose / `.env` 到 A 规则内；
2. 或用 `compose_apply` 重新部署（不需要密码）；
3. 应用实例用 `app_deploy mode=redeploy`；
4. 不能修的先 `compose_down` / `app_stop` 再移出。

## 9. 残余风险

- **软链检查与 TOCTOU（R-25b-fix 后仍存）**：guard 的检查与动作落盘之间，
  目录仍可能被换成软链（`file_restore` 的 copy 前后复核同理）。检查是
  `symlink_metadata` 级的，不是 `openat`/`O_NOFOLLOW` 级；绑定挂载与硬链接
  也没有识别。修复关闭的是「检查时已经存在的软链」这条静默路径，不是把
  整个写路径变成原子操作；`file_restore` 写后复核失败会报错，但文件可能
  已经写入。
- **软链兼容限制（R-25b-fix）**：`data_dir`、白名单根（如 `<data_dir>/nginx`
  与 `00-zaobot.conf`）**及其任何一级子目录**是软链时，相关剧本写入会以
  `SymlinkPath` 失败。升级前请改用实体目录（先复制数据再切换配置），这是
  刻意的写入边界，不是误报。
- **`file_restore` 预演也要求备份存在**：软链/备份/父目录校验在 dry 也执行；
  若自定义剧本的备份由前序步骤在真跑时才生成、预演时尚不存在，预演会失败。
  内置 WAF 回滚只在真跑执行（`failed && !dry`），不受影响。
- **目标为非普通文件未覆盖**：软链检查只识别软链。`file_restore` 目标若是
  设备 / FIFO / socket 等非普通文件，写前不拒绝（仅在 `copy` 后复核目标必须
  是普通文件，此时可能已写入）；`file_write` / `file_copy` 的临时文件 +
  rename 也不单独识别目标类型。
- **派生写路径不单独过 guard**：`file_write` / `include_ensure` 的
  `.zaobot-tmp`、`.bak-zaobot-*`，以及 `file_restore` 的备份路径等派生写入不
  单独登记在 `written_paths`，安全依赖目标路径检查与动作自身校验。预先存在
  的同名软链由本批的 `symlink` 目标敏感检查与文件页规则约束，仍属残余。
- **类型化动作不在本次软链检查内**：SSH / 防火墙 / WAF / 证书 / 站点备份恢复
  （解压）等不走 `written_paths`，按各自固定目标与校验执行（站点解压由
  `zaobot_files` 安全解压拒绝软链条目/目标）。
- **`SensitiveHost` 清单非穷尽**：清单只覆盖已识别的提权路径。`/etc/anacrontab`、
  `/etc/logrotate.d/*`、`/root/.ssh/config` 等可被 root 进程读取/执行的路径
  仍在自由区，剧本可直接写。它不是白名单，也不保证「没命中就安全」。
- **TOCTOU**：预检与 `docker compose` 启动之间，磁盘上的文件仍可能被改
  （文件页写入需要当前密码，但不消除窗口）。真跑写后复检缩小了
  `compose_apply` 的窗口，不是原子操作。
- **`app_deploy` 的 up**：内置 manifest + `check_compose` 已检查渲染结果，
  但 up 前没有单独 on-disk 复检；并发改盘属于残余。
- **自定义剧本的通用写**：敏感宿主清单之外的自由区（`/var/www`、`/srv`）
  仍可写；这是有意的运维能力，不等于沙箱。`site_write` 的 `site_root` 仍由
  参数决定，只要不落进禁区/敏感清单。
- **`file_write` 仍是通用能力**：敏感清单挡的是可提权路径，不是所有宿主
  文件。需要写宿主组件配置时请走对应安全动作（SSH/防火墙/WAF/站点/证书）。
- **内容复检 ≠ 登录再认证**：它不证明「是人本人在操作」，只证明「这份内容
  过不了 A 规则就不启动」。C2b 的密码门与文件页的 `needs_reauth` 是另外两层。
- **文件页历史版本（M15-09，1.5.0）**：恢复走 `restore` 再认证 scope；只有宿主
  配置根的恢复会在写回前再备份当前文件（普通路径不自动备份，页面已说明）。
  恢复与其它写一样是 `symlink_metadata` 级检查 + 原子 rename，不是跨动作原子；
  复制前后复核失败会报错但文件可能已写入（见上）。token 绑定操作类型（M15-10），
  仍未绑定具体路径。
- 本 ADR **不声称「被盗会话无法提权」**：面板以 root 运行，登录会话本身
  就是 root 入口；本 ADR 关闭的是两条具体的静默路径（恶意 compose 启动、
  通用写敏感宿主路径），不改变整体信任模型。