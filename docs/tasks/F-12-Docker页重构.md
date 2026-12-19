# F-12 Docker 页重构（九页签；网站联动的唯一入口在容器行）

> 依据 `docs/ADR-024` §2.2/§2.3。在 F-03 容器页基础上改造：**更名 Docker、去掉独立的「网站」页签**，
> 容器行提供「接入网站（反向代理）」动作，调用 F-11 的 `openProxyFromContainer`。
> 依赖 F-11（联动的对话框）；依赖 B-03 的镜像备注与「使用中」关系（**没有 B-03 时先做只读，
> 备注与可清理标记标「未上线」**，并在回复里说明）。

## 页签

`总览 / 容器 / 本地镜像 / 线上镜像 / 编排 / 网络 / 存储卷 / 仓库 / 设置`。

1. **总览**：daemon 状态与版本、容器（总/运行/停止）、镜像数、卷数、网络数；
   `docker system df` 的 类型/总数/活跃/大小/可回收（`GET /containers?df=1` 已有）；
   daemon 不可用时的引导（去设置/检查），不画空图。
2. **容器**：沿用 F-03 的列表/抽屉/动作矩阵；**新增行操作「接入网站（反向代理）」**：
   运行中且有发布端口时可用；点击 → F-11 的反向代理对话框，预填目标与备注；
   成功后 toast + 「去 网站 → 反向代理」链接；已关联的容器行显示站点标签（若接口能给，否则按 proxy 站点 upstream 匹配）。
3. **本地镜像**：一张表：仓库:标签、12 位 ID、大小、创建时间、使用中的容器数、备注、可清理标记；
   顶部「已用 / 未用 / 可清理 / 保留」筛选（若 B-03 未就绪：只显示 未用/已用 由容器引用来算，
   备注列禁用并写「备注需后端支持」）。清理动作走既有 `docker_cleanup`（预演→执行），不做逐条删除以外的批量。
4. **线上镜像**：**未上线占位**（说明：需要访问外部 Registry、凭据与 SSRF 评估，本期不做）。
5. **编排**：沿用 F-03 的 Compose 段；新增「快速部署」：compose 原文 + `.env` 原文两栏 →
   `POST /api/compose/validate` 校验（env 只做非空/行格式检查）→ 写 `compose.yaml` 与 `.env` → 预演 → 执行；
   `.env` 内容不进报告与 toast。若 B-03 未做 env 支持，先只读禁用并说明。
6. **网络 / 存储卷**：沿用 F-03；删除确认与只读规则不变。
7. **仓库**：只读展示 `registry-mirrors` 与 daemon 版本（若接口没有则显示「未上线」）。
8. **设置**：只读展示 daemon 版本、存储驱动、日志驱动、compose 路径；「加速 URL / 日志切割 / IPv6」标「未上线：
   需要修改 daemon.json，后续任务」；**不提供写入**。

## 路由与命名

- 路径仍为 `#/containers`（保留旧深链接），侧栏标签改为 **Docker**；页面标题「Docker」。
- 页签状态进地址（`?tab=overview|containers|images-local|images-remote|compose|networks|volumes|registries|settings`）。

## 验收

```bash
cd web-next && npm run build && npm test        # 基线 + 本任务 >= 24 条，两次
cd .. && node scripts/web-test.mjs              # 1904
cd .. && python scripts/devbox.py build
python scripts/smoke-agent.py --keep            # 376 / 0
```

- 浏览器证据 `dist/verify/f-12/`：九个页签、容器→反代接入（预填与成功跳转）、本地镜像筛选与未上线标注、
  编排、设置只读、1440/1024/768/375、明暗；控制台与网络干净。
- 只在 `zaobot-smoke-ui-` 前缀资源上操作；真实外部容器/项目只看不点。

## 可改文件

```
web-next/src/pages/containers/**（页面重构）
web-next/src/lib/**
web-next/src/components/**
web-next/src/**/*.test.*
web-next/src/lib/routes.ts（label 改为 Docker）
dist/verify/f-12/**
```

不碰 `crates/**`、`scripts/**`、旧前端、`pages/sites/**`（联动入口由 F-11 提供）。

## 回复里说明

- 九个页签的可用/只读/未上线状态
- 容器→反代的预填逻辑与成功后跳转
- 镜像「已用/未用/可清理」的计算方式（B-03 就绪前后分别是什么）
- 快速部署的 env 处理（未就绪时的占位）
- 功能对照（相对 F-03 逐条：保留/新增/移除）
- 测试数与两次输出；四宽度量化；截图清单；冒烟/旧测试数字；未验证项、需裁决的事