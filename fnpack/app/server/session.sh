#!/bin/bash
# X 会话脚本：开窗管 + 全屏 solune（由 cmd/main 通过 xinit 拉起）
xset s off 2>/dev/null
xset s noblank 2>/dev/null
xset +dpms 2>/dev/null
xset dpms 0 0 0 2>/dev/null
xset -b 2>/dev/null
openbox >/dev/null 2>&1 &
sleep 1
exec "$SOLUNE_BIN"
