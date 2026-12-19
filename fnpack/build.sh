#!/bin/bash
# 打包昼夕 Solune fnOS 应用为 solune.fpk
set -e
cd "$(dirname "$0")"
FNPACK="${FNPACK:-}"
if [ -z "$FNPACK" ]; then
  if command -v fnpack >/dev/null 2>&1; then
    FNPACK="$(command -v fnpack)"
  elif [ -x /usr/local/bin/fnpack ]; then
    FNPACK=/usr/local/bin/fnpack
  else
    echo "fnpack not found: 请把 fnpack 加入 PATH 或设置 FNPACK=/path/to/fnpack" >&2
    exit 1
  fi
fi
# 用 fnOS(bookworm/glibc2.36) 兼容的二进制
SRC_BIN="${SOLUNE_BIN:-$(dirname "$0")/../solune-bin-fnos}"
cp -f ../webui/settings.html ../webui/settings.js ../webui/solune_settings_core.py app/server/
cp -f "$SRC_BIN" app/server/solune
chmod +x app/server/solune
"$FNPACK" build
echo "==> $(pwd)/solune.fpk"
ls -la solune.fpk
