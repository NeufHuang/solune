#!/bin/bash
# 打包昼夕 Solune fnOS 应用为 solune.fpk
# 说明：app/server/solune 必须是带 `--features kms` 的 fnOS(glibc<=2.36) 兼容二进制。
set -e
cd "$(dirname "$0")"
FNPACK="${FNPACK:-}"
if [ -z "$FNPACK" ]; then
  if command -v fnpack >/dev/null 2>&1; then
    FNPACK="$(command -v fnpack)"
  else
    echo "fnpack not found: 请把 fnpack 加入 PATH 或设置 FNPACK=/path/to/fnpack" >&2
    exit 1
  fi
fi

# 前端与设置页后端源头在 webui/，打包时拷入（不入库）
cp -f ../webui/settings.html ../webui/settings.js ../webui/solune_settings_core.py app/server/

# 也可用 SOLUNE_BIN 指定新构建的产物（需 --features kms，glibc <= 2.36）
if [ -n "${SOLUNE_BIN:-}" ]; then
  cp -f "$SOLUNE_BIN" app/server/solune
fi
if [ ! -f app/server/solune ]; then
  echo "缺少看板二进制 app/server/solune（请先用 fnOS 的 rust:bookworm 容器构建 --features kms 二进制，再用 SOLUNE_BIN 指定）" >&2
  exit 1
fi
chmod +x app/server/solune app/server/mjpeg_ui.py

# 正式上架必须使用开发者证书签名；本地调试可显式 SOLUNE_NOSIGN=1
if [ "${SOLUNE_NOSIGN:-0}" = "1" ]; then
  echo "警告：以未签名模式打包（仅本地测试，不能提交应用中心）" >&2
  "$FNPACK" build --nosign
else
  if ! "$FNPACK" cert status >/dev/null 2>&1; then
    cat >&2 <<'MSG'
未检测到 fnOS 开发者签名证书，无法生成可提交的安装包。
请先（私钥不要提交到仓库）：
  openssl req -new -newkey rsa:2048 -nodes -keyout developer.key -out developer.csr \
    -subj "/CN=fnOS Development/O=fnOS/OU=P1"
  # 用 fnOS 开发者平台签发 developer.crt
  fnpack cert import -key ./developer.key -crt ./developer.crt
  fnpack cert status
本地临时测试可执行：SOLUNE_NOSIGN=1 bash build.sh
MSG
    exit 1
  fi
  "$FNPACK" build
fi
echo "==> $(pwd)/solune.fpk"
ls -la solune.fpk
