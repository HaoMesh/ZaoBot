# M16-08 冒烟：站点类型、证书与 ACME（Pebble）

> **修订（2026-11-22，M16-03~06 合入后）**：
> 1. **内置剧本现在是 47 个**（M16-04 `cert_issue`、M16-06 `site_backup` + `site_restore`）。
>    `scripts/smoke-agent.py` 至少两处（约 2541、2678 行）写死「44 个」，本任务改为断言
>    `len(builtin::...)==47` 或从接口动态取数，别再把数字写死；`crates/server/src/routes_playbook.rs`
>    与 `crates/playbook/src/builtin.rs` 的数量断言已由 M16-06 同步为 47。
> 2. M16 段追加四组真实链路（全部在沙箱，不碰宿主 `/etc/nginx`、`/etc/letsencrypt`）：
>    - **证书库**：openssl 现场生成一对 → `POST /api/certs/upload`（断言响应无 `PRIVATE KEY`）→
>      `verify` → 列表 `usable`；`path` 引用沙箱文件 → 删除只删记录；被站点引用时 `in_use_by`。
>    - **HTTPS**：沙箱建站 → `site_apply` 写 `spec.https.files` → 断言配置里 80 块 ACME+301、
>      443 块证书两行/HSTS/http2；保存后 `GET /api/waf` 的 coverage 仍包含该站（WAF include 没丢）。
>    - **日志/片段**：写 300 行日志 → 读尾部/清空 confirm；片段新建/写入/被引用删除 400/移除后删除；
>      >512KB 只读尾部；维护轮转用 51MB 稀疏文件造，断言 `.1` 与空 `.log`。
>    - **备份**：`POST .../backups` → tar 只含配置+被引用片段 → 改配置 → `restore`（pre-restore 存在、
>      nginx_test/reload 顺序）→ 11 次后只留 10 份 → 路径穿越 400。
> 3. Pebble 段沿用下文：只连 Pebble，`PEBBLE_VA_ALWAYS_VALID=1`、`PEBBLE_VA_NOSLEEP=1`；
>    `cert_issue` 的 `server`/`ca_bundle` 参数已由 M16-04 实现。签发成功后断言
>    `source=acme` 入库、`live/<domain>/` 两个文件存在；不碰真实 Let's Encrypt。
> 4. 已知遗留：`certbot_issue` 动作层没有「域名必须是面板站点」的第二道校验（接口层有）；
>    本任务只在冒烟里验证接口层，动作层的硬校验记 backlog（M20-06 复审）。
> 5. 并发约束：只改 `scripts/smoke-agent.py`；不改前端与 `crates/**`。

> 依赖 M16-01 ~ M16-07 全部合入、M12-13 的冒烟骨架。只改 `scripts/smoke-agent.py`，
> 新增一段（接在 M15-05 的段之后）。

## 红线

- 宿主 `/etc/nginx` 一个字节不动（沿用现有冒烟「跑前后 sha256 相同」的断言）
- ACME **只连 Pebble**，绝不连 Let's Encrypt 生产端点
- Pebble 用 Docker 起，容器名带 `zaobot-smoke-` 前缀，跑完删除；不 pull 大镜像
- 站点全部建在沙箱 `site_root` 下，跑完删除目录

## Pebble 夹具

```bash
docker run -d --name zaobot-smoke-pebble \
  -p 14000:14000 -p 5002:5002 \
  -e PEBBLE_VA_ALWAYS_VALID=1 \
  -e PEBBLE_VA_NOSLEEP=1 \
  letsencrypt/pebble:latest
```

- `PEBBLE_VA_ALWAYS_VALID=1`：跳过 HTTP-01 的真实回连。沙箱里没有真的 80 端口监听，
  而本段要验证的是「certbot 与面板的调用链」，不是 Pebble 的验证器
- Pebble 的 HTTPS 端点自签，证书在容器
  `/test/certs/pebble.minica.pem`——`docker cp` 到沙箱，作为 `ca_bundle` 传给 `cert_issue`
- 先探测镜像是否已存在：不存在才 `docker pull`，结束时**不删镜像**
  （Pebble 是公共测试镜像，留着下次快）；容器必删

## 新增一段（约 35 个断言）

### 1. 四种类型生成与启用

```
site_apply  static    example.test  root=<沙箱>/www     → 配置含 root / try_files / acme-challenge location
site_apply  proxy     proxy.test    upstream=http://127.0.0.1:8080 websocket=true → 配置含 Upgrade 两行
site_apply  php       php.test      php=unix:<沙箱>/php.sock → 配置含 fastcgi_pass
site_apply  redirect  old.test      to=https://new.test 301 → 配置含 return 301
```

- 每个断言：配置文件存在、`zaobot-meta` 可解析回同一份 spec、`sites-enabled` 软链存在、
  `nginx_test`（假脚本）被调用的次数递增
- 非法 spec（upstream 含变量）→ 剧本失败且报告指出字段

### 2. 证书库

```
上传自签证书（openssl 现场生成）→ 列表可见、指纹非空、私钥不在任何响应里
path 引用同一个文件 → 列表两条，来源不同
删除 path 那条 → 文件仍在
删除 upload 那条 → 沙箱 certs 目录下对应目录消失
```

### 3. ACME（Pebble）

```
POST /api/certs/acme {domain: acme.test, server: https://127.0.0.1:14000/dir,
                      ca_bundle: <沙箱>/pebble.minica.pem}
→ 成功：证书库里多一条 source=acme；/etc/letsencrypt/live/acme.test 存在
```

- **注意**：这一步会写宿主的 `/etc/letsencrypt`。用系统 certbot 的 `--config-dir/--work-dir/
  --logs-dir` 重定向到沙箱！动作参数要支持这三个路径吗？——M16-04 的动作只接受 `server` 与
  `ca_bundle`。**本任务先在动作里补三个目录参数（默认空 = 系统默认）**，
  冒烟传沙箱路径；这属于 M16-04 的遗漏，允许在本任务补，写进回复
- 断言沙箱的 live 目录里两个文件、证书可被 `openssl x509` 读出
- 不测真实续期（certbot.timer 不碰）

### 4. 日志与片段

```
站点日志：从沙箱 logs 写 100 行 → API 读到最后 20 行
清空 → 0 字节
片段：建一个、绑到站点、改站点 spec 引用它 → 配置含 include
删除被引用的片段 → 400
```

### 5. 备份与恢复

```
site_backup → tar 存在；改配置；site_restore → 配置回到备份版本
坏备份（含 ../）→ 拒绝
```

## 可改文件

```
scripts/smoke-agent.py
crates/playbook/src/actions.rs       仅 certbot_issue 加 config-dir/work-dir/logs-dir 三参数
```

（这一处越界是任务书明确授权的，回复里要说明改动。）

## 验收

```bash
python scripts/smoke-agent.py            # 全段通过
docker ps -a --filter name=zaobot-smoke-  # 空
ls /etc/letsencrypt/live                    # 不含 acme.test（证明没污染宿主）
```

连跑两次，第二次也全绿。

## 硬约束

1. 绝不连 Let's Encrypt 生产端点；`staging` 参数不是「生产没问题」的借口，也不用
2. Pebble 容器必删；镜像可留
3. certbot 的三个目录参数在冒烟里必须指向沙箱
4. 清理在 try/finally 里
5. 其它段不改

## 回复里说明

- 为什么必须加三个目录参数，M16-04 漏了它们的影响是什么
- Pebble 的 ca_bundle 从容器里取的方式
- 两次连跑的时长（ACME 段大概占多少）
- `PEBBLE_VA_ALWAYS_VALID` 让测试跳过了什么、还覆盖了什么
