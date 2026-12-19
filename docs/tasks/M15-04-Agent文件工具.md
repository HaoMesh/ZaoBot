# M15-04 Agent 的只读文件工具

> 依赖 M15-01（`crates/files`）、M13-06（`AgentTools` 的扩展方式）。
> 先读：`docs/ADR-016-文件管理.md` 决策七、`crates/server/src/propose.rs`、
> `crates/files/src/policy.rs`（M15-01 的产物）。

## 〇、修订（2026-11-21，对照当前代码后追加；与下文冲突时以本节为准）

先读 `docs/ADR-016-文件管理.md` 的「决策九」。它改变了本任务最重要的一条规则。

1. **两个工具都走 Agent 专用的策略入口**：`file_read` 用 M15-01 的 `read_text_for_agent`
   （`classify_for_agent` + 私钥内容检查），不是 `read_text`。原因：Agent 读到的内容会进入
   发往第三方模型的请求，而它读的日志里可能有诱导它去读密钥的注入文本。
   - 凭据类文件 → `ok:false, kind:"secret"`，
     `error:"这是凭据类文件，Agent 不读取。需要时请在文件页自己打开。"`
   - `file_list` 照常列出这些文件的名字（名字不是秘密）
   - 没有任何参数、设置或提示词能绕开它；测试里要有「同一路径经软链、经 `..`、经重复斜杠」
     三种形态都被拒的断言
2. 工具总数现在是 16（M14-03 加了 `container_inspect`、`container_logs`），本任务之后是 **18**。
   `specs()` 的写法照 `propose.rs:292` 的 `container_inspect_spec`；
   测试照 `specs_expose_no_container_write_tools_and_no_duplicate_list`。
3. `zaobot_files` 的读函数是同步的，工具里用 `tokio::task::spawn_blocking` 包。
4. 可改文件（原任务书没列，补上）：

   ```
   crates/server/src/propose.rs
   crates/bot/src/prompt.rs                         仅当工具名被硬编码
   scripts/smoke-agent.py                             只改第 1830 行那条「十六个工具」断言（数字与文案 → 18）
   crates/server/web/js/pages/agent/abilities.js      READ_ONLY_TOOLS 加两个名字；硬边界清单加一句（见第 5 条）
   crates/server/web-tests/page-agent-abilities.test.js   工具清单 16 → 18，「未归类 0 个」的回归跟着改
   ```

   不改能力页的话，新工具会被标成红色「未归类」——M14-03 就这样漏过一次（由 M14-03b 补）。
5. 能力页的硬边界清单加一句，原文照写：
   「Agent 读到的文件内容会发给你配置的模型服务。凭据类文件（私钥、.env、shadow 等）它读不到，
   但这份清单挡不全——应用自己的配置文件里的口令仍可能被读到。」
6. `file_read` 的 description 末尾加：「凭据类文件（私钥、.env 等）读不到。」
7. 测试数下限从 12 提到 **18**。

### 验收增加

```bash
node scripts/web-test.mjs
```

### 回复里多说明一条

- `kind:"secret"` 的拒绝发生在读文件内容之前还是之后（路径命中应在之前；
  只有 PEM 内容检查在之后），被拒时内容有没有可能已经进了日志或 tracing

## 两个工具，没有第三个

| 工具 | 参数 | 返回 |
|---|---|---|
| `file_list` | `path`, `limit?`（1..200，缺省 100） | 名称、类型、大小、权限、修改时间；`truncated` |
| `file_read` | `path`, `offset?`（行号，从 1），`lines?`（1..500，缺省 200） | 带行号的文本片段；`truncated`、`total_lines` |

**Agent 永远没有写文件、删文件、改权限、压缩解压的工具。** 没有开关、没有「高级模式」。
它能做的写操作只有 `propose_playbook`，而剧本的写路径受 ADR-007 白名单约束。
这一条写进 `propose.rs` 模块头的注释，与「Agent 没有 approve 工具」并列。

## 实现要点

- 两个工具都经由 `zaobot_files::FileSystem`（M15-01），**不自己碰 `std::fs`**——
  禁区判断只有一份实现
- `file_read` 的行切片：按 `\n` 切（CRLF 的 `\r` 去掉），`offset` 越界返回空数组 +
  `total_lines`；单次返回最多 500 行且总字符 ≤ 8000（循环再截一次）
- 二进制/非 UTF-8 → `ok:false, kind:"unsupported", error:"这不是 UTF-8 文本文件"`
- 禁区（`master.key`、`zaobot.db*`）→ `ok:false, kind:"forbidden", error:"该路径受面板保护"`
- `/proc` `/sys` 读取允许，`kind` 正常返回；写工具不存在所以不用担心
- 结果信封与其它工具一致；`data` 里**不返回绝对路径之外的东西**（没有文件内容全文）

## 系统提示词

`crates/bot/src/prompt.rs` 里对工具的说明由工具名清单驱动，工具 descriptions 自己写清楚：

- `file_list`：「列出一个目录的内容。机器上的绝大多数路径都可读，但面板自己的密钥与数据库不可见。」
- `file_read`：「读一个文本文件的片段。用于查看配置与日志。不要用它读二进制文件。」

不需要改 prompt.rs 的结构，除非工具 name 出现在硬编码列表里（检查一遍，有就改成从清单来）。

## 测试（≥ 12）

| 组 | 用例 |
|---|---|
| list | 正常目录；limit 截断；不存在 404 类错误；禁区路径 forbidden |
| read | 行号正确；offset/lines 切片；越界 offset 返回空且 total_lines 正确；8000 字符上限；CRLF 行号正确；二进制 unsupported；非 UTF-8 unsupported |
| 安全 | `../../etc/shadow` 之类路径经 policy 归类（不是禁区时是可以读的——测试要断言的是**没有被绕过 policy**，例如读 master.key 通过任何相对路径形态都 forbidden） |
| 清单 | `specs()` 里文件工具恰好两个，且没有写类工具（断言 name 不含 write/delete/upload） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
python scripts/smoke-agent.py
```

## 回复里说明

- prompt.rs 里工具名是否被硬编码，你改了什么
- `file_read` 的 CRLF 处理：行内容里还保留 `\r` 吗
- 8000 字符截断后 `truncated` 与「还有多少行没看」是怎么表达的
