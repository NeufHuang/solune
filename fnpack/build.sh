#!/bin/bash
# 打包昼夕 Solune fnOS 应用为 solune.fpk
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
# 用 fnOS(bookworm/glibc2.36) 兼容的二进制；默认沿用 app/server/solune，
# 也可用 SOLUNE_BIN 指定新构建的产物
SRC_BIN="${SOLUNE_BIN:-}"
cp -f ../webui/settings.html ../webui/settings.js ../webui/solune_settings_core.py app/server/
if [ -n "$SRC_BIN" ]; then
  cp -f "$SRC_BIN" app/server/solune
fi
chmod +x app/server/solune
# 本应用按未签名本地包发布（fnpack 1.3.x 默认要求开发者证书）
"$FNPACK" build --nosign
echo "==> $(pwd)/solune.fpk"
ls -la solune.fpk
