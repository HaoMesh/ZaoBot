#!/usr/bin/env bash
# 在 ubi9（RHEL 9.9，glibc 2.34）容器内部执行：装工具链 + 编 zaobot-cli。
# 通过 `podman run -v <项目>:/src -v <缓存>:/root/.cargo ... bash /rhel/build-in-rhel9.sh` 调用，
# 不在宿主上拼长 -c 字符串（PATH 里的空格和括号会把它撕碎）。
set -euo pipefail

echo "== 目标系统 =="
cat /etc/redhat-release
# 注意：`| head -1` 会让左侧进程吃 SIGPIPE，配合 set -o pipefail 直接把脚本打死。
# 这里用 sed -n 1p（会读完输入，不会提前关闭管道）。
ldd --version 2>&1 | sed -n '1p'

echo "== 依赖 =="
dnf -y -q install gcc make tar gzip which git ca-certificates findutils perl-interpreter procps-ng 2>&1 | tail -3

export RUSTUP_HOME=/root/.rustup
export CARGO_HOME=/root/.cargo
export RUSTUP_DIST_SERVER=https://rsproxy.cn
export RUSTUP_UPDATE_ROOT=https://rsproxy.cn/rustup

echo "== Rust 工具链 =="
# 注意：/root/.cargo/bin/cargo 可能只是个 shim（工具链本体在 RUSTUP_HOME 里，
# 没一起挂持久卷时 shim 活着但找不到 toolchain）。所以用 --version 实测，不只看文件存在。
if /root/.cargo/bin/cargo --version >/dev/null 2>&1; then
    echo "已存在：$(/root/.cargo/bin/cargo --version)"
else
    curl -sSf --max-time 60 https://rsproxy.cn/rustup-init.sh \
        | sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path 2>&1 | tail -3
fi
/root/.cargo/bin/rustc --version
/root/.cargo/bin/cargo --version

echo "== crates 源 =="
mkdir -p /root/.cargo
if ! grep -q rsproxy-sparse /root/.cargo/config.toml 2>/dev/null; then
    cat >> /root/.cargo/config.toml <<'EOF'
[source.crates-io]
replace-with = "rsproxy-sparse"

[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"

[net]
git-fetch-with-cli = true
EOF
fi

echo "== 编译（release，默认沿用 Cargo.toml 官方 profile：opt-level=z + fat LTO + codegen-units=1 + strip）=="
cd /src
if [ "${ZAOBOT_SMALL_MEMORY:-0}" = "1" ]; then
    # 仅供小内存机器本地验证：显式降级，不要用于正式发布包。
    echo "小内存模式：ZAOBOT_SMALL_MEMORY=1（关闭 fat LTO，产物不是发布基线）"
    export CARGO_PROFILE_RELEASE_LTO=false
    export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
    export CARGO_PROFILE_RELEASE_OPT_LEVEL=2
fi
CARGO_BUILD_JOBS="${JOBS:-8}" \
    /root/.cargo/bin/cargo build --release -p zaobot-cli --locked 2>&1 | tail -25

echo "== 产物 =="
ls -l target/release/zaobot
echo -n "最高 GLIBC 需求："
objdump -T target/release/zaobot | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 || true
echo -n "弱符号告警检查："
if objdump -T target/release/zaobot | grep -q 'GLIBC_2\.3[5-9]'; then
    echo "仍有 2.35+ 符号，检查是否在 RHEL 外编译"
else
    echo "干净（≤ 2.34）"
fi
