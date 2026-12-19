# M13-05 Agent 设置与「它能做什么」页

> 依赖 M12-27（设置页、`models` 服务）、M12-04（设置注册表）、M12-21（Agent 栏）。
> 先读 `crates/core/src/settings.rs` 的 DEFS、`crates/server/src/routes_settings.rs`、
> `crates/server/src/routes_agent.rs`、`js/pages/settings/**`、`js/pages/agent/**`。

## 一、设置页新增「Agent」分段

`#/settings?tab=agent`：

```
PageHeader  Agent
Sheet Agent 预算
  最多步数             [ 6 ] 步        （范围 3~20，help 来自后端）
  单次工具结果上限      [ 8000 ] 字符   （2000~32000）
  历史消息条数          [ 40 ] 条       （10~100）
  对话记录保留          [ 90 ] 天       （7~3650）
Sheet 默认模型
  [下拉：provider 列表]   ← 存 provider_id；缺省「跟随默认模型」
```

- 前三项与保留期来自 `GET /settings` 的 `section === 'Agent'`，保存走现有 `PUT /settings`
- 默认模型不是 settings 表里的字符串：它是 `providers.is_default` 的另一种表达。
  **本任务只在界面上提供「设为默认模型」的快捷方式**（调 `POST /providers/{id}/default`），
  不新增存储；下拉的当前值就是 `is_default` 的那个 provider
- 保存后提示「下一次对话生效」；已开的对话不重启

## 二、「它能做什么」页

`#/agent?tab=abilities` 或独立 `#/agent/abilities`（按 M12-12 的路由表选择，优先子路径）：

```
PageHeader  Agent 能做什么
Sheet 它现在能调用哪些工具
  Table：工具名 · 用途一句话 · 只读/可提议
Sheet 它不能做什么
  五条硬边界（文字照写）：
  - 不能执行命令、不能写文件、不能改配置
  - 只能提出剧本提案；批准是人点的
  - 提案 30 分钟过期，过期不自动执行
  - 看不到 master.key 与 zaobot.db
  - 不能批准自己的提案
Sheet 它的预算
  从设置读：最多 N 步、单结果 M 字符、历史 K 条
Sheet 当前模型
  provider 名称 · 协议 · 模型 · 是否支持工具调用（supports_tools）
  未配置时给「去配置模型」
```

- 工具清单：`GET /agent/tools`（已有接口，返回 `specs`）。展示 name + description 的
  第一句；「只读/可提议」按名称表判断（现有 11 个系统工具 + 4 个提议工具 + M13-06 的 3 个）
- 文案不吹能力，写清边界（ADR-010 同一原则：不演出安全感）

## 可改文件

```
crates/server/web/js/pages/settings/**       新增 Agent 分段
crates/server/web/js/pages/agent/**          abilities 子页
crates/server/web/assets/css/pages/settings.css  追加
crates/server/web/assets/css/pages/agent.css     追加
crates/server/web-tests/page-settings*.test.js
crates/server/web-tests/page-agent-abilities*.test.js
```

不许碰后端、`js/ui/**`、`js/lib/**`、别的页面、`next.html`。

## 测试（≥ 25）

| 组 | 用例 |
|---|---|
| 设置 | 四项显示后端 value/help/unit；只提交改过的键；范围校验；保存提示「下一次对话生效」 |
| 默认模型 | 下拉当前值 = is_default；切换调 default 接口并刷新；无 provider 时提示去配置 |
| 能力页 | 工具数量与后端一致；只读/可提议标签正确；五条边界逐条出现；预算数字来自设置；supports_tools 三态 |
| 错误 | settings 500 / tools 500 的就地错误与重试 |

## 回复里额外说明

- 「默认模型」用设置接口还是 provider 接口，你最终怎么做的
- 工具「只读/可提议」判断写在哪，新增工具时会不会漏
- 能力页与 ADR 的对应关系（文末列出处）
- 预算数字改了之后，正在进行的对话是否需要提示
