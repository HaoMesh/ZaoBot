#!/usr/bin/env bash
# 在 WSL 里跑 ZaoBot 本地 dev：编译 → 启动 → 打印首启管理员口令。
# 源码目录 /home/zok/zaobot 由 Windows 侧 rsync 同步（见 sync-zaobot.sh）。
set -euo pipefail
cd /home/zok/zaobot
PORT="${1:-20000}"
DATA_DIR="${ZAOBOT_DEV_DATA:-/home/zok/.zaobot-dev-data}"
mkdir -p "$DATA_DIR"
echo "[dev] build ..."
cargo build -p zaobot-cli
echo "[dev] start on 0.0.0.0:${PORT}, data=${DATA_DIR}"
echo "[dev] 本地检查用明文 HTTP：浏览器直接开 http://127.0.0.1:${PORT}，不会有自签证书告警。"
exec ./target/debug/zaobot --data-dir "$DATA_DIR" --port "$PORT" serve
