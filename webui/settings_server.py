#!/usr/bin/env python3
"""Solune Settings Server —— 独立设置面入口
先设置环境变量默认值，再导入 core 模块
"""
import os
# 先设置默认路径，core 导入时会读这些环境变量
os.environ.setdefault("SOLUNE_CONFIG_FILE", os.path.expanduser("~/.config/solune.json"))
os.environ.setdefault("SOLUNE_FAVORITES_FILE", os.path.expanduser("~/.config/kiosk_favorites"))
os.environ.setdefault("SOLUNE_HIDDEN_FILE", os.path.expanduser("~/.config/kiosk_hidden"))
os.environ.setdefault("SOLUNE_HOSTS_FILE", os.path.expanduser("~/.config/kiosk_hosts"))
os.environ.setdefault("SOLUNE_TOKEN_FILE", os.path.expanduser("~/.config/ha_refresh_token"))

# 导入顺序硬约束：先设 env 再 import core
import argparse
from solune_settings_core import make_server

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=6080, help="Listen port, default 6080")
    ap.add_argument("--bind", default="127.0.0.1", help="Bind address, default 127.0.0.1")
    a = ap.parse_args()
    
    httpd = make_server(a.bind, a.port)
    print(f"solune-settings-server on {a.bind}:{a.port}", flush=True)
    httpd.serve_forever()

if __name__ == "__main__":
    main()
