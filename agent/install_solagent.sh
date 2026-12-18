#!/bin/bash
# install_solagent.sh —— 在目标 Linux 机上编译并安装 solagent（systemd 服务）
# 用法:
#   本机安装:  bash install_solagent.sh
#   远端安装:  bash install_solagent.sh user@host [ssh_port]
# 依赖: 目标机 docker（rust:bookworm 镜像，可拉取）；纯 rustc 单文件编译。
set -eu
SRC_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="${1:-}"

build_and_install_local() {
  local work; work=$(mktemp -d)
  cp "$SRC_DIR/solagent.rs" "$work/"
  if command -v docker >/dev/null 2>&1; then
    echo "==> docker rust:bookworm 编译（glibc 兼容旧系统）"
    (cd "$work" && sudo docker run --rm -v "$work":/w -w /w rust:bookworm \
      bash -c 'rustc -O --edition 2021 solagent.rs -o solagent && strip solagent')
  else
    echo "==> 本机 rustc 编译"
    (cd "$work" && rustc -O --edition 2021 solagent.rs -o solagent && strip solagent 2>/dev/null || true)
  fi
  sudo install -m755 "$work/solagent" /usr/local/bin/solagent
  sudo install -m644 "$SRC_DIR/solagent.service" /etc/systemd/system/solagent.service
  sudo systemctl daemon-reload
  sudo systemctl enable --now solagent
  sleep 1.5
  systemctl is-active solagent
  curl -s --max-time 5 http://127.0.0.1:61210/ | head -c 300; echo
  rm -rf "$work"
  echo "==> solagent installed & running on :61210"
}

if [ -z "$TARGET" ]; then
  build_and_install_local
else
  PORT="${2:-22}"
  echo "==> 远端安装 $TARGET"
  scp -P "$PORT" "$SRC_DIR/solagent.rs" "$SRC_DIR/solagent.service" "$SRC_DIR/install_solagent.sh" "$TARGET:/tmp/"
  ssh -p "$PORT" "$TARGET" 'bash /tmp/install_solagent.sh'
fi
