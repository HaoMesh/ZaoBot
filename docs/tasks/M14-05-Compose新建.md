# M14-05 从表单创建 Compose 项目

> 依赖 M14-03（接口与剧本）、M14-04（容器页）、M12-02（stdin）。
> 先读 `docs/ADR-015-容器管理.md` 决策三、`crates/playbook/playbooks/compose_apply.yaml`（M14-02 的产物）。

## 做到什么

容器页 Compose 分段的「新建项目」按钮可用：填项目名、粘贴 YAML、校验、保存并启动。

## 可改文件

```
crates/server/src/routes_containers.rs       加一个校验接口
crates/server/src/lib.rs                     路由注册
crates/server/web/js/pages/containers/**     新建项目对话框
crates/server/web-tests/page-containers*.test.js
```

不许碰：`crates/docker`、`crates/playbook/**`（剧本已够用）、别的页面、旧前端。

## 一、校验接口

```http
POST /api/compose/validate
{ "project": "myapp", "yaml": "services:\n  web:\n    image: nginx\n" }
→ 200 { "valid": true, "services": ["web"], "warnings": [] }
→ 200 { "valid": false, "error": "…" }
```

- 用 M12-02 的 stdin：`docker compose -f - -p <project> config --services`
  把 YAML 从 stdin 喂进去，**不落盘**（校验阶段不写文件）
- `project` 过 `ProjectName` 校验；`yaml` ≤ 256 KB
- `config --services` 的输出就是服务名列表（一行一个），顺带当作校验成功的结果
- 失败时把 docker 的 stderr 整理成一句话（去掉 `line N: ` 前缀以外的噪音？不要过度处理，
  原文对用户最有用）
- docker 不存在 → `valid: false, error: "这台机器没有安装 Docker"`
- 接口是只读的（不落盘），进「短」组
- **不在这里创建项目**。创建 = 写文件 + 启动容器，走 `compose_apply` 剧本

## 二、前端对话框

```
新建 Compose 项目
项目名   [myapp            ]   只许小写字母、数字、下划线、连字符
compose.yaml
[ 大号 textarea，等宽，最小 12 行 ]
[校验]   ← 不发请求就保存时也要先校验
提示：YAML 原样保存到面板目录并执行 up -d。面板不会替你检查镜像是否存在。
[取消] [保存并启动]
```

流程：

1. 填项目名 + YAML → 点「校验」（或直接点保存，先自动校验一次）
2. `valid: false` → 错误显示在对话框里，不关闭
3. `valid: true` → 展示服务清单（「将启动 3 个服务：web、db、cache」），
   **同时把 YAML 里的 `volumes:` 段原样展示**（ADR-015：compose 能挂任意宿主路径，
   让人看清它要碰哪里；没有 volumes 段就写「没有宿主挂载」）
4. 点「保存并启动」→ 二次确认（`confirm`，正文含项目名与服务数）→
   `runs.runDirect('compose_apply', {project, file_content})`
   —— 它是「会改内容」档，但校验已经是 dry-run 的等价物；
   `compose_apply` 内部的 pull/up 有预演能力，这里用 `dryThenRun` 会跑两次 up，
   所以用 `runDirect` 并在确认框里说清「将拉取镜像并启动容器」。
   **任务书允许的例外，写进回复**
5. 成功 → 关闭对话框、toast「已启动」、切到 Compose 分段并刷新

项目名已存在（`GET /compose/projects` 里有同名）→ 前端直接拒绝，不发请求。

## 三、测试（≥ 12）

| 组 | 用例 |
|---|---|
| 校验 | valid:false 显示错误且不关框；valid:true 显示服务清单；有 volumes 时展示原文、没有时显示「没有宿主挂载」 |
| 名称 | 非法字符前端拦截；重名拦截；合法名通过 |
| 提交 | 确认框内容；调用 `runDirect('compose_apply', {project, file_content})`；成功后切分段并刷新；失败留在对话框并显示 failureText |
| 接口 | 后端：合法 YAML → services 列表；非法 → valid:false 且 error 非空；project 非法 400；超 256KB 413；docker 未安装的文案 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-server
node scripts/web-test.mjs
python scripts/smoke-agent.py
```

## 硬约束

1. 校验不落盘；创建只走 `compose_apply`
2. 前端不拼 `<data_dir>` 路径：`compose_apply` 用内置变量 `{{ zaobot.compose_root }}`
   渲染路径（M14-02 的 Engine setter 与 `Scope.zaobot`，见 ADR-004 §8），
   前端只传 project + file_content
3. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- 为什么用 `runDirect` 而不是 `dryThenRun`，你同意这个取舍吗
- `config --services` 在 stdin 模式下对相对路径 `build:` 的行为（校验通过但 up 会失败？）
- volumes 段展示是原样 YAML 还是解析后的清单，为什么
