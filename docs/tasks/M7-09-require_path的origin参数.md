# M7-09 `require_path` 的 `origin` 参数（预演回归修复）

> 任务书。**这是 M7-08 的续作**——M7-08 只把 `file_stat` 换成 `require_path`，
> 但换完发现一个更深的回归：预演会失败。
> 上位文档：`docs/ADR-008-站点生命周期.md`

## 背景：一个真实的回归

M7-08 把 `backup_dir.yaml` 的 `verify` 从 `file_stat` 改成了 `require_path { expect: file }`。
改完 `propose::tests::good_proposal_creates_draft_with_artifact` 红了。

原因链：

```
propose 工具提交草案前先跑一次预演（M4 的设计：预演不过就不建提案）
  → 预演里 backup_dir 的 verify 用 require_path 断言 tar 产物存在
  → 预演里的 tar_gz 只出计划、不写文件
  → 产物不存在 → require_path 失败 → 预演失败
  → 提案建不出来
```

**这不是测试写错了，是功能回归。** 「Agent 提议备份」这条链路被堵死了。

同一个坑 `site_create.yaml` 的 `verify` 也有（`expect: symlink`，预演时软链还没建），
只是没有测试跑到它。而 M7-04 的前端设计是「编辑前先预演」，那条链路会直接死。

## 为什么不能用「args 里有没有 `{{ steps.`」来判断

一个自然的想法是：预演时跳过「路径来自前序步骤」的断言。不够。

| 步骤 | 路径来源 | 性质 | 预演时该怎样 |
|---|---|---|---|
| `site_delete.check_conf` | params | **前提** | 真查（域名写错就该失败） |
| `site_create.verify` | params | **结果** | 跳过（软链还没建） |
| `backup_dir.verify` | steps | **结果** | 跳过 |

前两行的路径**都是 params 拼的**，光看拼法分不开「前提」和「结果」。
所以必须让剧本作者自己声明，引擎不猜。

## 目标：给 `require_path` 加 `origin` 参数

| 名字 | 类型 | 必填 | 默认 |
|---|---|---|---|
| `path` | 绝对路径 | 是 | — |
| `expect` | `exists` \| `absent` \| `symlink` \| `file` \| `dir` | 否 | `exists` |
| `origin` | `input` \| `output` | 否 | `input` |

语义：

- **`input`（默认）**——外部给的前提。**预演也真查**，与现在的行为完全一致。
  `site_delete` 的两个 `check_*` 步骤属于这类：删之前必须确认配置在、软链在，
  预演时也该确认（域名写错要在预演阶段就失败）。
- **`output`**——本剧本自己产出的东西。`dry_run` 时**不查盘**，直接返回
  `Ok`，text 写「预演：产物尚未生成，断言留到真跑」，`fields` 里带 `deferred=true`。
  真跑时照常断言。

未知 `origin` 值 → 参数错误，消息里列出 `input` / `output`。

### 实现位置

放在 `require_path` 内部，**不要动 `engine.rs`**——动作的 `execute` 已经拿到 `dry`：

```rust
if dry && origin == Origin::Output {
    return Ok(StepOutput {
        text: format!("预演：{} 由本剧本产出，断言留到真跑", path.as_str()),
        fields: BTreeMap::from([("deferred".to_string(), "true".to_string())]),
        plan: vec![],
    });
}
```

`Origin` 用 enum + `from_str`，与已有的 `Expect` 保持同一风格（去 `actions.rs` 里看
`Expect` 是怎么写的，照抄结构）。

## 可改动的文件

```
crates/playbook/src/actions.rs                 require_path 加 origin + Origin enum + 单测
crates/playbook/playbooks/site_create.yaml     verify 加 origin: output
crates/playbook/playbooks/site_delete.yaml     verify 加 origin: output
crates/playbook/playbooks/backup_dir.yaml      verify 加 origin: output
```

**不要碰**：`crates/server`、`crates/sites`、`web/`、`engine.rs`（不需要改）。

## 三个剧本各改哪里

### `site_create.yaml`

```yaml
  - id: verify
    name: 确认已启用
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
      expect: symlink
      origin: output        # ← 加这一行
```

### `site_delete.yaml`

```yaml
  - id: verify
    name: 确认配置已删除
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      expect: absent
      origin: output        # ← 加这一行
```

`check_conf` 与 `check_enabled` **不动**（它们是 input，默认值就对）。

### `backup_dir.yaml`

```yaml
  - id: verify
    name: 校验产物
    action: require_path
    args:
      path: "{{ steps.archive.path }}"
      expect: file
      origin: output        # ← 加这一行
```

## 单测（加在 `require_path` 已有的测试旁边）

| 场景 | 期望 |
|---|---|
| `origin: output` + `dry=true` + 路径不存在 | **Ok**，text 含「预演」，`fields["deferred"]=="true"` |
| `origin: output` + `dry=false` + 路径不存在 | **Err**（真跑时必须真断言） |
| `origin: output` + `dry=true` + 路径**存在** | Ok（跳过与否都不该出错） |
| `origin: input` + `dry=true` + 路径不存在 | **Err**（回归保护：前提不因预演而放松） |
| 非法 `origin`（比如 `out`） | Err，消息列出 `input`/`output` |
| 不传 `origin` | 行为与现在完全一致 |

## 完成标准

1. `propose::tests::good_proposal_creates_draft_with_artifact` **必须绿**
   —— 这是本次回归的探测器，它绿了才说明「Agent 能提议备份」恢复了
2. `python scripts/devbox.py test` 全过（基线 290）
3. clippy 零警告
4. `grep -rn "origin: output" crates/playbook/playbooks/` 恰好三处
5. `grep -rn "action: file_stat" crates/playbook/playbooks/` 为空
6. **三个剧本的预演都能过**。验证方式（不用真跑）：
   ```bash
   # 起一个临时实例，对三个剧本各发一次 dry_run
   # backup_dir 用 /tmp 下的临时目录，site_create 用假 nginx 或看它是否卡在 requires.adopted
   ```
   如果搭环境成本高，至少用单测覆盖「require_path 在 dry+output 下返回 Ok」，
   并在回复里说明你实际验到了哪一步。

## 验收命令

```bash
python scripts/devbox.py test
ssh frf 'export PATH=$HOME/.cargo/bin:$PATH; cd /app/github/ZaoBot && cargo clippy --all-targets 2>&1 | grep -cE "^(warning|error)"'
grep -rn "origin: output" crates/playbook/playbooks/ | wc -l    # 3
grep -rn "action: file_stat" crates/playbook/playbooks/ | wc -l # 0
```

## 回复里说明

- `Origin` 你写成什么样（贴 enum 定义）
- `deferred` 这个字段名你觉得合适吗，有没有更好的
- 「预演时跳过 output 断言」这件事，会不会让预演给出虚假的安心感？
  如果会，你在报告文字里怎么弥补（这是设计问题，想清楚再答）
