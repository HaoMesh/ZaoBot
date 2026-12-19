# syntax=docker/dockerfile:1
#
# Zao browser/desktop worker image (ADR-069 P2, rootless Podman runtime).
#
# Node 24 + system Chromium + Xvfb/fluxbox/x11vnc/websockify/noVNC, running the
# same workers/browser/server.mjs as the process runtime. The container runs as
# the unprivileged `zao` user (uid/gid 1001); the zaobot starts it with a
# read-only root filesystem, tmpfs mounts, dropped capabilities, no host mounts
# and no container socket.
#
# Build with workers/browser/build-image.sh as the dedicated rootless user
# `zao-box`, then pin the resulting image ID through
# ZAOBOT_PODMAN_IMAGE_DIGEST (the script writes workers/browser/image.lock).
# The base reference is fully qualified so buildah never consults a registry
# alias; pre-pull it once (`podman pull docker.io/library/node:24-bookworm-slim`)
# when the host cannot reach Docker Hub directly.
FROM docker.io/library/node:24-bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive \
    BROWSER_CHROMIUM=/usr/bin/chromium \
    BROWSER_NO_SANDBOX=1 \
    BROWSER_BIND=0.0.0.0 \
    COMPUTER_VNC_BIND=0.0.0.0 \
    HOME=/home/zao

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates \
      chromium \
      fluxbox \
      fonts-dejavu-core \
      novnc \
      websockify \
      x11vnc \
      xvfb \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /opt/zao/workers/browser
COPY package.json package-lock.json ./
RUN npm ci --omit=dev && npm cache clean --force
COPY server.mjs ./

# Dedicated non-root account. uid/gid 1001 because the base image already uses
# 1000 for `node`; ZAOBOT_PODMAN_* defaults in the zaobot match these numbers.
RUN groupadd --gid 1001 zao \
 && useradd --uid 1001 --gid 1001 --create-home --home-dir /home/zao \
      --shell /usr/sbin/nologin zao \
 && chown -R zao:zao /opt/zao

USER 1001:1001
# The zaobot publishes these on 127.0.0.1 only; inside the container network
# namespace the worker/websockify bind 0.0.0.0.
EXPOSE 8790 6080
ENTRYPOINT ["node", "/opt/zao/workers/browser/server.mjs"]
