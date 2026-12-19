#!/usr/bin/env bash
# 测试机构建环境初始化。幂等，可重复执行。
set -uo pipefail

say() { printf '\n[%s] %s\n' "$(date +%H:%M:%S)" "$*"; }

say "1/5 检查 swap"
if [ ! -f /swapfile ]; then
    fallocate -l 2G /swapfile 2>/dev/null || dd if=/dev/zero of=/swapfile bs=1M count=2048 status=none
    chmod 600 /swapfile
    mkswap /swapfile >/dev/null
    swapon /swapfile
    grep -q '^/swapfile' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
    say "swap 2G 已启用"
else
    say "swap 已存在"
fi

export RUSTUP_HOME=/root/.rustup
export CARGO_HOME=/root/.cargo
export PATH=/root/.cargo/bin:$PATH

say "2/5 安装 Rust 工具链"
if command -v cargo >/dev/null 2>&1; then
    say "已安装：$(cargo --version)"
else
    # 这台机器解析不了 sh.rustup.rs，走 rsproxy 的 rustup 镜像。
    # 若镜像也挂了再考虑挂代理。
    export RUSTUP_DIST_SERVER="https://rsproxy.cn"
    export RUSTUP_UPDATE_ROOT="https://rsproxy.cn/rustup"
    if ! curl -sSf --max-time 30 https://rsproxy.cn/rustup-init.sh -o /tmp/rustup.sh; then
        say "rsproxy 不可用，回退清华镜像"
        export RUSTUP_DIST_SERVER="https://mirrors.tuna.tsinghua.edu.cn/rustup"
        unset RUSTUP_UPDATE_ROOT
        curl -sSf --max-time 30 https://sh.rustup.rs -o /tmp/rustup.sh || {
            say "官方脚本也不可达，请配置代理后重试"
            exit 1
        }
    fi
    sh /tmp/rustup.sh -y --profile minimal --default-toolchain stable --no-modify-path
    grep -q 'cargo/bin' /root/.bashrc || echo 'export PATH=/root/.cargo/bin:$PATH' >> /root/.bashrc
    say "安装完成：$(/root/.cargo/bin/cargo --version 2>/dev/null || echo 失败)"
fi

say "3/5 配置 crates 镜像（rsproxy）"
mkdir -p "$CARGO_HOME"
cat > "$CARGO_HOME/config.toml" <<'EOF'
[source.crates-io]
replace-with = "rsproxy-sparse"

[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"

[net]
git-fetch-with-cli = true

[build]
jobs = 2
EOF

say "4/5 验证网络"
timeout 15 curl -sI https://rsproxy.cn/index/config.json | head -1 || echo "rsproxy 直连失败"
timeout 15 curl -sI https://static.rust-lang.org | head -1 || echo "rust-lang 直连失败"

say "5/5 环境摘要"
echo "  OS      $(. /etc/os-release; echo $PRETTY_NAME)"
echo "  ARCH    $(uname -m)"
echo "  CPU     $(nproc) 核"
echo "  MEM     $(free -m | awk '/^Mem:/{print $2" MB"}')"
echo "  DISK    $(df -h / | awk 'NR==2{print $4" 可用"}')"
echo "  RUST    $(cargo --version 2>/dev/null || echo 未安装)"
echo "  GCC     $(gcc --version | head -1)"
say "完成"
