#!/usr/bin/env bash
# Build the Zao browser/desktop worker image for the rootless Podman runtime
# (ADR-069 P2) and record its image ID for ZAOBOT_PODMAN_IMAGE_DIGEST.
#
# Must run as root: rootless Podman storage is per-user, so the image is built
# as the dedicated `zao-box` account that the zaobot later runs containers as.
#
#   sudo workers/browser/build-image.sh
#
# Environment:
#   ZAOBOT_PODMAN_USER   rootless user          (default zao-box)
#   ZAOBOT_PODMAN_IMAGE  image reference/tag    (default localhost/zao-browser-worker:0.2.0)
#
# Upgrades are explicit: rebuild, update ZAOBOT_PODMAN_IMAGE_DIGEST from
# image.lock and restart the zaobot. Nothing updates automatically.
set -euo pipefail

USER_NAME="${ZAOBOT_PODMAN_USER:-zao-box}"
IMAGE="${ZAOBOT_PODMAN_IMAGE:-localhost/zao-browser-worker:0.2.0}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "$(id -u)" -ne 0 ]; then
  echo "build-image.sh 必须以 root 运行（rootless 构建以 ${USER_NAME} 用户执行）" >&2
  exit 1
fi
if ! id -u "$USER_NAME" >/dev/null 2>&1; then
  echo "用户 ${USER_NAME} 不存在。请先创建：" >&2
  echo "  useradd --system --create-home --shell /usr/sbin/nologin ${USER_NAME}" >&2
  echo "  usermod --add-subuids 200000-265535 --add-subgids 200000-265535 ${USER_NAME}" >&2
  exit 1
fi

# Rootless Podman needs a runtime dir and home owned by the build user.
install -d -m 0700 -o "$USER_NAME" -g "$USER_NAME" "/run/${USER_NAME}"
install -d -m 0700 -o "$USER_NAME" -g "$USER_NAME" "/home/${USER_NAME}/.local/share/containers"

RUN=(runuser -u "$USER_NAME" -- env -C / "HOME=/home/${USER_NAME}" "XDG_RUNTIME_DIR=/run/${USER_NAME}" TMPDIR=/tmp)

# cgroupfs manager: the build user has no systemd user session, so runc cannot
# create a transient systemd scope through DBus/polkit for each build step.
"${RUN[@]}" podman --cgroup-manager=cgroupfs build -t "$IMAGE" "$HERE"

DIGEST="$("${RUN[@]}" podman image inspect --format '{{.Id}}' "$IMAGE" | tr -d '[:space:]')"
printf 'ZAOBOT_PODMAN_IMAGE=%s\nZAOBOT_PODMAN_IMAGE_DIGEST=%s\n' "$IMAGE" "$DIGEST" >"$HERE/image.lock"
echo "已构建 ${IMAGE}"
echo "镜像摘要 ${DIGEST}（已写入 workers/browser/image.lock）"
