# M11-02 `file_copy` 动作 + `site_import` 剧本

## 背景

`docs/ADR-011-导入已有站点.md`。决策一：导入是**复制**，不是移动、不是就地接管。
决策二：导入的产物只写 `sites-available`，**不建 `sites-enabled` 软链**。
决策五：导入后**不 reload**。

这个任务是「导入」这个动作本身：一个新动作 + 一个新剧本。**不做 HTTP 接口、不做前端。**

## 要做的四件事

### 一、新动作 `file_copy`（第 21 个动作）

| 参数 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `from` | 绝对路径 | 是 | 源文件。**可以在任何位置，包括禁区** |
| `to` | 绝对路径 | 是 | 目标文件。**必须在白名单内** |
| `mode` | 八进制串 | 否 | 默认 `0644` |
| `header` | 字符串 | 否 | 写在目标文件最前面的几行注释 |

签名与风格照 `file_write`（`crates/playbook/src/actions.rs`）：
用 `tokio::fs`，不用 `cp` 子进程。

**必须做的**：

1. **大小上限 256KB**，和 `file_write` 一致。防止误把日志当配置复制
2. **源不存在 / 不是普通文件 → Err**，消息带完整路径
3. **目标已存在 → Err**，消息写清「目标已存在，导入不覆盖已有站点」。
   不覆盖是 ADR-011 决策六：新建和导入是两个语义，覆盖会丢掉 ZaoBot 里可能有的人工改动
4. **目标父目录不存在 → Err**，提示「先加一步 mkdir_p」（照 `file_write` 的写法）
5. **写前备份**：目标已存在时不可能（上面拒绝了），所以这条不需要——
   但要在注释里说明「为什么不备份」：`file_copy` 只创建新文件，目标存在就拒绝
6. **原子写**：先写 `{to}.zaobot-tmp` 再 rename。照 `file_write` 的做法
7. **软链**：`from` 是软链时**跟随**（复制内容）。在注释里写明这个选择

`header` 的处理：如果给了，目标内容是 `header` + 原文件内容。
`header` 里的模板变量由剧本层渲染好再传进来，动作层不认识模板。
**`header` 末尾不带换行时自动补一个**，否则会和原文件的第一个 token 粘在一起。

**预演（`dry`）**：只出计划，不读源文件大小也可以（读一下更好，能报出字节数——

但 `dry` 下读源文件是 IO，可以接受，因为它本来就是只读操作）。计划字符串形如：

```
copy /etc/nginx/sites-available/foo.conf -> /var/lib/zaobot/nginx/sites-available/foo.com.conf (1234 bytes)
```

### 二、`written_paths` 要认 `file_copy`

`crates/playbook/src/guard.rs:167`：

```rust
let key = match action {
    "mkdir_p" | "file_write" | "unlink" => "path",
    "symlink" => "link",
    "tar_gz" => "dest",
    "prune_files" => "dir",
    "file_copy" => "to",        // ← 加这行
    _ => return Vec::new(),
};
```

**只算 `to`，不算 `from`。** 这是整个项目里唯一一个「读禁区、写白名单」的动作：
- 读禁区不造成损害（宿主配置本来就是可读的，`discover` 一直在读）
- 写白名单是硬约束

要在 `written_paths` 的文档注释里写清这个不对称，并加一个单测：
`file_copy` 的 `from` 指向 `/etc/nginx/x.conf`、`to` 在 `/tmp` → 守门只检查 `to`，通过。

### 三、`require_path` 的 `absent` 消息改成中性

`crates/playbook/src/actions.rs` 里 `expect: absent` 失败时的消息现在是：

```
{path} 仍然存在（当前是 {kind}），删除没有生效
```

「删除没有生效」是给 `site_delete` 的 verify 写的。但导入剧本要用 `absent` 来检查
「目标不能已存在」，会显示成「删除没有生效」——**用户根本没在删除**。

改成：

```
{path} 仍然存在（当前是 {kind}）
```

这是 M10-02 同一个方向的修正：断言失败的消息不该假设调用者是谁。
`site_delete` 的 verify 步骤 name 是「确认配置已删除」，配上「仍然存在」完全够。

**注意**：M10-02 已经改过 `require_path` 的「不存在」消息（去掉「删除站点前请确认域名」），
这次只改 `absent` 那一条。用 `grep -n "删除没有生效" crates/` 定位。

### 四、新剧本 `site_import`

`crates/playbook/playbooks/site_import.yaml`：

```yaml
id: site_import
name: 导入已有站点
description: ...（见下）
category: 站点
requires:
  adopted: nginx
params:
  - name: domain
    kind: domain
    required: true
  - name: source
    kind: path
    required: true
    help: 要导入的配置文件绝对路径（通常是宿主 sites-available 下的那个）
  - name: site_root
    kind: path
    required: true
    help: ZaoBot 的站点目录，通常是 {data_dir}/nginx
steps:
  - id: check_source
    name: 检查源配置
    action: require_path
    args:
      path: "{{ params.source }}"
      expect: file
  - id: check_conflict
    name: 检查目标未被占用
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      expect: absent
  - id: ensure_dir
    name: 确保目录存在
    action: mkdir_p
    args:
      path: "{{ params.site_root }}/sites-available"
      mode: "0755"
  - id: copy
    name: 复制配置
    action: file_copy
    args:
      from: "{{ params.source }}"
      to: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      mode: "0644"
      header: |
        # 由 ZaoBot 生成：从 {{ params.source }} 导入于 {{ now }}
        # 这份配置尚未启用。启用前请确认宿主侧的站点已禁用并 reload。
    rollback:
      action: unlink
      args:
        path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
  - id: verify
    name: 确认已导入
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      expect: file
      origin: output
```

**五个步骤的顺序理由**（写进 YAML 注释）：

1. `check_source` 在最前：源不存在时不该建任何东西
2. `check_conflict` 在 `mkdir_p` 之前：冲突是「不该做」，不是「做失败了」
3. `ensure_dir` 在 `copy` 之前：`file_copy` 的父目录必须存在
4. `copy` 有 `rollback`：虽然 `file_copy` 只新建文件（目标已存在会拒绝），
   但失败了要是不清掉半个文件，下次重试会撞「目标已存在」
5. `verify` 用 `origin: output`：预演里产物还不存在

**关键：没有 `enable`、没有 `nginx_test`、没有 `nginx_reload`。**
理由在 ADR-011 决策二和决策五。YAML 顶部要用注释写清，否则后来人会以为漏了。

**为什么 header 里有「由 ZaoBot 生成」**：`crates/sites` 的 `ZAOBOT_MARK` 判据是文件头
512 字节内出现「由 ZaoBot 生成」。加上它，导入的配置在站点列表里会显示为
「ZaoBot 管理的站」——从导入那一刻起，它确实归 ZaoBot 管了（ADR-011 决策七）。

**`description` 要写什么**：不是「导入站点」，是告诉用户这件事的真实后果。

```
把宿主上已有的站点配置复制到 ZaoBot 目录。
只复制配置文件——证书、站点文件、include 的 snippet 都留在宿主原地。
导入后站点是「已导入、未启用」状态：你需要在宿主侧禁用原站并 reload，
再回到站点页点「启用」。面板不会替你动宿主的目录。
```

### 五、注册

`crates/playbook/src/builtin.rs`：`SOURCES` 加一行，两处 `len()` 断言 6 → 7
（`builtin.rs` 与 `crates/server/src/routes_playbook.rs`，用 `grep -rn "len(), 6" crates/` 确认）。

## 单测（≥ 8）

### `file_copy`（4 条）

1. 正常复制：内容一致 + 目标 mode 是 0644
2. `header` 生效：目标文件前几行是 header，且和原内容之间有一个换行
3. 目标已存在 → Err，消息含「已存在」与「不覆盖」
4. 源不存在 → Err
5. 预演：不创建文件，`plan` 里有 `copy ... -> ...` 且含字节数

### `written_paths`（1 条）

6. `file_copy` 只返回 `to`，`from` 不在返回值里

### 剧本（2 条）

7. `site_import` 的步骤 id 顺序是
   `[check_source, check_conflict, ensure_dir, copy, verify]`
8. `site_import` **不含** `nginx_reload` / `nginx_test` / `symlink` 步骤
   （这是 ADR-011 决策二的硬约束，必须有测试守住）
9. `copy` 步骤有 `rollback`，且 rollback 的 `action` 是 `unlink`

**第 8 条最重要**：它是「不建软链、不 reload」这个决策的唯一守卫。
将来谁觉得「导入时顺手启用多方便」，这条会红。

## 硬约束

1. **不在 Windows 跑 cargo**。用 `python scripts/devbox.py test`；clippy 用
   `ssh frf 'export PATH=$HOME/.cargo/bin:$PATH; cd /app/github/ZaoBot && cargo clippy --all-targets 2>&1 | tail -30'`
2. 可改文件 4 个：`crates/playbook/src/actions.rs`、`crates/playbook/src/guard.rs`、
   `crates/playbook/src/builtin.rs`、`crates/playbook/playbooks/site_import.yaml`（新建）+
   `crates/server/src/routes_playbook.rs`（只改那个 `len()` 断言）
3. **不要碰** `crates/sites`（另一个任务正在改它）、`crates/discover`、`web/`
4. 当前测试基线 **381 个**（另一任务会先加一些，以你接手时的实测为准）
5. **不要在这台机器上真跑 `systemctl reload nginx`**（FRF 的 nginx 服务着另外 6 个项目）

## 回复里说明

- `file_copy` 的 `header` 拼接逻辑（贴代码）：怎么保证不粘行
- 「只算 `to` 不算 `from`」你写在哪、为什么这不算漏洞
- 第 8 条测试（不含 reload/symlink）写成了什么样
- `absent` 消息改完后，`site_delete` 的测试有没有红
- 你觉得 `file_copy` 加 `header` 是不是过度设计，纯复制 + 剧本先写头是不是更好（**给你的判断**）