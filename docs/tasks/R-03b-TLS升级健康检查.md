# R-03b 补丁：启用 TLS 后仍可安装/升级（健康检查双协议）

> R-03 验收发现：一旦实例启用了内置 TLS，`install.sh` 的升级健康检查仍用
> `http://127.0.0.1:<port>/api/health`，会一直失败并自动回滚，导致「开了 TLS 就再也升不了级」。
> 这是运维阻塞，必须修。

## 可改文件

```
scripts/install.sh
docs/安装与升级.md
dist/release/0.3.0/**     重新生成
```

不许碰产品代码、`release.py`、`devbox.py`、`smoke-agent.py`。

## 要做的

1. 健康检查（install/upgrade 共用）改为**双协议**：
   - 先试 `curl -fsS --max-time 2 http://127.0.0.1:<port>/api/health`
   - 失败再试 `curl -fsSk --max-time 2 https://127.0.0.1:<port>/api/health`
     （自签证书需要 `-k`；files 证书同样适用；只读本机健康检查，不涉及外部信任）
   - wget 回退同样加 `--no-check-certificate` 的 https 尝试
   - 解析 body 里 `"ok":true` 的逻辑不变
2. 测试根模式增加一个**仅测试用**环境变量 `ZAOBOT_TEST_EXTRA_ARGS`：非空时追加到手动启动
   面板的参数里（生产分支不使用）。用于演练 TLS 下的 install/upgrade。
3. FRF 测试根演练：
   - `ZAOBOT_TEST_EXTRA_ARGS="--tls selfsigned"` 安装 0.3.0 → 健康检查走 https 通过
   - 用版本字符串替换出的 0.3.1 测试包 upgrade → 校验和、停服务、替换、https 健康检查、
     版本 0.3.1 全过
   - 不带 TLS 的普通 install/upgrade 仍通过
   - 篡改包/缺校验和/exit1 回滚不受影响（抽验一条）
   - 清理 `/tmp`，无残留
4. 重新生成 0.3.0 包（二进制不变），更新 `dist/release/0.3.0/` 的 tar/.sha256/SHA256SUMS/MANIFEST。
5. `docs/安装与升级.md`：删掉「已启用 TLS 时升级会失败」的限制说明，改为「健康检查自动尝试
   HTTP 与 HTTPS（自签用 -k）」。

## 验收

- `sh -n` 与 `dash -n` 通过
- TLS 测试根 install + upgrade 全 PASS；普通模式回归 PASS
- 新包 sha256/大小/`zaobot --version` 写进回复
- 未真实安装 systemd 服务、无残留

## 回复

- 双协议健康检查的实现与 wget 回退
- ZAOBOT_TEST_EXTRA_ARGS 的作用域（只在测试根模式）
- 四类演练结果
- 新包哈希与文档改动
