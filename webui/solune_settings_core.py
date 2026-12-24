#!/usr/bin/env python3
"""Solune Settings Core —— 多端通用设置面核心逻辑
从 fnpack/app/server/mjpeg_ui.py 逐行抽取，逻辑完全不变
"""
import argparse, base64, datetime, glob, json, math, os, random, socket, ssl, struct, subprocess, threading, time, urllib.parse, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# ---------------- 运行期配置路径（导入前由调用方设置 env） ----------------
CFG_FILE = os.environ.get("SOLUNE_CONFIG_FILE", "/var/apps/solune/var/solune.json")
FAV_FILE = os.environ.get("SOLUNE_FAVORITES_FILE", "/var/apps/solune/var/kiosk_favorites")
HID_FILE = os.environ.get("SOLUNE_HIDDEN_FILE", "/var/apps/solune/var/kiosk_hidden")
HOSTS_FILE = os.environ.get("SOLUNE_HOSTS_FILE", "/var/apps/solune/var/kiosk_hosts")
TOKEN_FILE = os.environ.get("SOLUNE_TOKEN_FILE", "/var/apps/solune/var/ha_refresh_token")
HA_URL = os.environ.get("SOLUNE_HA_URL", "http://127.0.0.1:8123").rstrip("/")
# client_id 与 HA 地址解耦：保持与已签发刷新令牌时的 client_id 一致
HA_CLIENT_ID = os.environ.get("SOLUNE_HA_CLIENT_ID", "http://127.0.0.1:8123/")

PAGE_KEYS = ("info", "devices", "resources", "life", "monitor", "photos")
TOGGLE_DOMAINS = ("switch", "input_boolean", "fan", "humidifier", "media_player", "cover", "light")
SENSOR_CLASSES = ("temperature", "humidity", "power", "energy", "battery", "illuminance",
                  "carbon_dioxide", "pm25", "voltage", "current")
ROTATIONS = (0, 90, 180, 270)

def default_cfg():
    return {"pages": {k: True for k in PAGE_KEYS}, "rotate_seconds": 0, "refresh_seconds": 4,
            "rotation": 0, "brightness": 0, "auto_brightness": False, "screen_timeout": 0,
            "resolution": "", "home_switches": [], "home_cols": 2, "home_rows": 4,
            "screen": "",
            "info_panel": "switches", "info_panel_interval": 10,
            "photo_dir": "", "photo_interval": 15,
            "indoor_temp_entity": "", "indoor_humidity_entity": "",
            "countdowns": [],
            "ha_url": HA_URL,
            "weather_city": "广州", "weather_lat": 23.1294, "weather_lon": 113.2644}

def valid_resolution(s):
    """分辨率字符串必须为空（自动）或 WxH 形式，且尺寸在 xrandr 合理范围内。"""
    if not isinstance(s, str):
        return False
    s = s.strip().lower()
    if s == "":
        return True
    parts = s.split("x")
    if len(parts) != 2 or not parts[0].isdigit() or not parts[1].isdigit():
        return False
    w, h = int(parts[0]), int(parts[1])
    return 1 <= w <= 16384 and 1 <= h <= 16384

def valid_screen(s):
    """首选屏幕标识：空（自动）或 DRM 连接器名（`接口-序号`）。与 Rust valid_screen 同口径。"""
    if not isinstance(s, str):
        return False
    s = s.strip()
    if s == "":
        return True
    if len(s) > 32 or "-" not in s:
        return False
    name, _, idx = s.rpartition("-")
    if not name or not idx:
        return False
    if not all((c.isascii() and (c.isalnum() or c == "-")) for c in name):
        return False
    return all(c.isascii() and c.isdigit() for c in idx)

def clean_ha_url(v):
    """HA 地址：trim、去尾部斜杠、仅允许 http(s)，非法回退默认地址。"""
    if not isinstance(v, str):
        return HA_URL
    t = v.strip().rstrip("/")
    if (0 < len(t) <= 255 and (t.startswith("http://") or t.startswith("https://"))
            and not any(ch.isspace() or ch in "?#" for ch in t)):
        rest = t.split("://", 1)[1]
        if rest.split("/", 1)[0]:
            return t
    return HA_URL

def sanitize_cfg(c):
    """与 Rust 侧 SoluneCfg::sanitize 完全一致。"""
    cfg = default_cfg()
    if isinstance(c, dict):
        cfg["ha_url"] = clean_ha_url(c.get("ha_url", ""))
        pages = c.get("pages")
        if isinstance(pages, dict):
            for k in PAGE_KEYS:
                cfg["pages"][k] = bool(pages.get(k, True))
        try:
            cfg["rotate_seconds"] = max(0, min(3600, int(c.get("rotate_seconds", 0))))
        except Exception:
            pass
        try:
            cfg["refresh_seconds"] = max(2, min(30, int(c.get("refresh_seconds", 4))))
        except Exception:
            pass
        try:
            r = int(c.get("rotation", 0))
            if r in ROTATIONS:
                cfg["rotation"] = r
        except Exception:
            pass
        try:
            cfg["brightness"] = max(0, min(100, int(c.get("brightness", 0))))
        except Exception:
            pass
        try:
            cfg["screen_timeout"] = max(0, min(86400, int(c.get("screen_timeout", 0))))
        except Exception:
            pass
        r = c.get("resolution", "")
        if isinstance(r, str) and valid_resolution(r):
            cfg["resolution"] = r.strip().lower()
        scr = c.get("screen", "")
        if isinstance(scr, str) and valid_screen(scr):
            cfg["screen"] = scr.strip()
        hs = c.get("home_switches")
        if isinstance(hs, list):
            cfg["home_switches"] = [str(x).strip() for x in hs[:16]]
        try:
            cols = max(1, min(4, int(c.get("home_cols", 2))))
        except Exception:
            cols = 2
        try:
            rows = max(1, min(4, int(c.get("home_rows", 4))))
        except Exception:
            rows = 4
        cfg["home_cols"], cfg["home_rows"] = cols, rows
        ip = c.get("info_panel")
        if isinstance(ip, str) and ip in ("switches", "resources", "todos", "notes", "todo_notes", "album"):
            cfg["info_panel"] = ip
        try:
            cfg["info_panel_interval"] = max(3, min(3600, int(c.get("info_panel_interval", 10))))
        except Exception:
            pass
        pd = c.get("photo_dir")
        if isinstance(pd, str):
            pd = "".join(ch for ch in pd.strip() if ch >= " " and ord(ch) != 127)[:512].strip()
            cfg["photo_dir"] = pd
        try:
            cfg["photo_interval"] = max(3, min(3600, int(c.get("photo_interval", 15))))
        except Exception:
            pass
        def _clean_sensor(v):
            if not isinstance(v, str):
                return ""
            v = v.strip()
            if (7 < len(v) <= 128 and v.startswith("sensor.")
                    and all(ch.isascii() and (ch.isalnum() or ch in "._") for ch in v)):
                return v
            return ""
        cfg["indoor_temp_entity"] = _clean_sensor(c.get("indoor_temp_entity", ""))
        cfg["indoor_humidity_entity"] = _clean_sensor(c.get("indoor_humidity_entity", ""))
        cds = c.get("countdowns")
        if isinstance(cds, list):
            out_cd = []
            for it in cds[:12]:
                if not isinstance(it, dict):
                    continue
                name = str(it.get("name", ""))
                name = "".join(ch for ch in name.strip() if ch >= " " and ord(ch) != 127)[:24].strip()
                date = str(it.get("date", "")).strip()
                if not name or len(date) != 10 or date[4] != "-" or date[7] != "-":
                    continue
                try:
                    datetime.date.fromisoformat(date)
                except Exception:
                    continue
                out_cd.append({"name": name, "date": date, "repeat": bool(it.get("repeat", False))})
            cfg["countdowns"] = out_cd
        wc = c.get("weather_city")
        if isinstance(wc, str):
            wc = "".join(ch for ch in wc.strip() if ch >= " " and ord(ch) != 127)[:24].strip()
            if wc:
                cfg["weather_city"] = wc
        try:
            lat = float(c.get("weather_lat"))
            lon = float(c.get("weather_lon"))
            if math.isfinite(lat) and math.isfinite(lon) and -90 <= lat <= 90 and -180 <= lon <= 180:
                cfg["weather_lat"] = round(lat, 4)
                cfg["weather_lon"] = round(lon, 4)
        except Exception:
            pass
        cfg["auto_brightness"] = bool(c.get("auto_brightness", False))
    if not any(cfg["pages"].values()):
        cfg["pages"]["info"] = True  # 全关兜底，避免黑屏
    return cfg

def read_cfg():
    try:
        with open(CFG_FILE, "r", encoding="utf-8") as f:
            return sanitize_cfg(json.load(f))
    except Exception:
        return default_cfg()

def read_list(path):
    out = []
    try:
        with open(path, "r", encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if line and not line.startswith("#"):
                    out.append(line)
    except Exception:
        pass
    return out

def atomic_write(path, data):
    d = os.path.dirname(path) or "."
    tmp = os.path.join(d, ".%s.tmp" % os.path.basename(path))
    with open(tmp, "w", encoding="utf-8") as f:
        f.write(data)
    os.replace(tmp, path)

def save_cfg(cfg, favorites, hidden):
    atomic_write(CFG_FILE, json.dumps(cfg, ensure_ascii=False, indent=2) + "\n")
    atomic_write(FAV_FILE, "".join(e + "\n" for e in favorites))
    atomic_write(HID_FILE, "".join(e + "\n" for e in hidden))

def token_configured():
    """HA 长期令牌是否已配置（只返回布尔，从不回显内容）。"""
    try:
        return os.path.isfile(TOKEN_FILE) and os.path.getsize(TOKEN_FILE) > 0
    except OSError:
        return False

def valid_token(tok):
    """令牌只能是不含空白/控制字符的非空字符串，长度 <= 4096。"""
    if not isinstance(tok, str):
        return False
    tok = tok.strip()
    if not tok or len(tok) > 4096:
        return False
    return not any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in tok)

def save_token(tok):
    """原子写入 HA 令牌，权限保持 600，绝不写日志。"""
    d = os.path.dirname(TOKEN_FILE) or "."
    os.makedirs(d, exist_ok=True)
    tmp = os.path.join(d, ".%s.tmp" % os.path.basename(TOKEN_FILE))
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(tok + "\n")
            f.flush()
            os.fsync(f.fileno())
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    try:
        os.chmod(tmp, 0o600)
    except OSError:
        pass
    os.replace(tmp, TOKEN_FILE)
    try:
        os.chmod(TOKEN_FILE, 0o600)
    except OSError:
        pass

# ---------------- 资源监控主机（与 Rust load_hosts 的 `名称|URL` 行格式一致） ----------------
# URL 两种数据源（Glances 支持已移除，2026-12-18）：
#   http(s)://（或旧写法 beszel+http://） → 轻量 Agent solagent，GET / 即回 beszel info JSON
#   beszel+ssh://host:port               → beszel 官方 agent，ssh 直拉
HOST_PREFIXES = ("http://", "https://", "beszel+http://", "beszel+ssh://")

def derive_kind(u):
    if u.startswith("beszel+ssh://"):
        return "beszel_ssh"
    if u.startswith("beszel+http://") or u.startswith("http://") or u.startswith("https://"):
        return "agent"
    return ""

def valid_host_url(u):
    """仅允许三种前缀，且不含 | / 空白 / 控制字符（避免 Rust 解析错位与 probe 越界）。"""
    if not isinstance(u, str):
        return False
    if not u.startswith(HOST_PREFIXES):
        return False
    if len(u) > 2048:
        return False
    return not any(c in u for c in "|\r\n\t ") and not any(ord(c) < 32 for c in u)

def valid_host_name(n):
    if not isinstance(n, str):
        return False
    n = n.strip()
    return bool(n) and len(n) <= 64 and not any(c in n for c in "|\r\n")

def parse_hosts(text):
    """读 `名称|URL` 行：跳 #/空，按第一个 | 分割，trim；非法行跳过。"""
    out = []
    for line in (text or "").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if "|" not in line:
            continue
        n, u = line.split("|", 1)
        n, u = n.strip(), u.strip()
        if valid_host_name(n) and valid_host_url(u):
            out.append({"name": n, "url": u})
    return out

def sanitize_hosts(lst):
    """校验 + 按 url 去重保序（与前端 settings.js sanitizeHosts 一致）。"""
    out, seen = [], set()
    for h in (lst or []):
        if not isinstance(h, dict):
            continue
        n = h.get("name", "")
        u = h.get("url", "")
        n = n.strip() if isinstance(n, str) else ""
        u = u.strip() if isinstance(u, str) else ""
        if not valid_host_name(n) or not valid_host_url(u):
            continue
        if u in seen:
            continue
        seen.add(u)
        out.append({"name": n, "url": u})
    return out

def read_hosts():
    try:
        with open(HOSTS_FILE, "r", encoding="utf-8") as f:
            return parse_hosts(f.read())
    except Exception:
        return []

def save_hosts(hosts):
    atomic_write(HOSTS_FILE, "".join("%s|%s\n" % (h["name"], h["url"]) for h in hosts))

BESZEL_KEY_FILE = os.environ.get("SOLUNE_BESZEL_KEY", "/var/apps/solune/var/beszel_agent_key")

def _info_row(v):
    """beszel CombinedData → 探测结果（与 Glances 分支同形状）。"""
    i = (v or {}).get("info") or {}
    return {"ok": True, "online": True,
            "cpu": round(float(i.get("cpu") or 0), 1),
            "mem": round(float(i.get("mp") or 0), 1),
            "disk": round(float(i.get("dp") or 0), 1)}

def probe_host(url):
    """按 scheme 探测：agent(http/beszel+http)=GET / 解析 info；beszel+ssh=ssh 直拉。"""
    if not valid_host_url(url):
        return {"ok": False, "error": "bad url"}
    kind = derive_kind(url)
    try:
        if kind == "beszel_ssh":
            addr = url[len("beszel+ssh://"):].rstrip("/")
            host, _, port = addr.rpartition(":")
            if not host or not port.isdigit():
                return {"ok": True, "online": False}
            out = subprocess.run(
                ["ssh", "-i", BESZEL_KEY_FILE, "-p", port,
                 "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no",
                 "-o", "UserKnownHostsFile=/dev/null", "-o", "ConnectTimeout=4",
                 "solune@" + host],
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=8)
            if out.returncode != 0:
                return {"ok": True, "online": False}
            return _info_row(json.loads(out.stdout.decode("utf-8", "replace")))
        # 轻量 Agent solagent（含旧 beszel+http:// 前缀）：GET 根路径即回 beszel JSON
        http_url = url[len("beszel+"):] if url.startswith("beszel+") else url
        req = urllib.request.Request(http_url)
        with urllib.request.urlopen(req, timeout=4) as r:
            return _info_row(json.loads(r.read().decode("utf-8", "replace")))
    except Exception:
        return {"ok": True, "online": False}

# ---------------- HA 实体列表（设置页名单用） ----------------
ha_at = {"token": "", "base": ""}

def ha_base():
    try:
        u = read_cfg().get("ha_url")
        if isinstance(u, str) and u:
            return u.rstrip("/")
    except Exception:
        pass
    return HA_URL

def ha_token():
    base = ha_base()
    if ha_at["token"] and ha_at.get("base") == base:
        return ha_at["token"]
    with open(TOKEN_FILE, "r", encoding="utf-8") as f:
        rt = f.read().strip()
    if not rt:
        raise RuntimeError("empty refresh token")
    body = urllib.parse.urlencode({
        "grant_type": "refresh_token", "refresh_token": rt,
        "client_id": HA_CLIENT_ID,
    }).encode()
    req = urllib.request.Request(base + "/auth/token", data=body, method="POST")
    with urllib.request.urlopen(req, timeout=5) as r:
        ha_at["token"] = json.loads(r.read().decode())["access_token"]
    ha_at["base"] = base
    return ha_at["token"]

def _ws_ha_call(types):
    """最小HA WebSocket客户端，批量调用config类API，仅标准库"""
    types = [t for t in types if t is not None]
    if not types:
        return []
    url = urllib.parse.urlparse(ha_base())
    host = url.hostname
    port = url.port or (443 if url.scheme == "https" else 80)
    path = "/api/websocket"
    # 建立连接
    sock = socket.create_connection((host, port), timeout=10)
    if url.scheme == "https":
        ctx = ssl.SSLContext()
        sock = ctx.wrap_socket(sock, server_hostname=host)
    try:
        # 握手
        key = base64.b64encode(random.getrandbits(128).to_bytes(16, "big")).decode()
        handshake = [
            f"GET {path} HTTP/1.1",
            f"Host: {host}:{port}",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {key}",
            "Sec-WebSocket-Version: 13",
            "", "",
        ]
        sock.sendall("\r\n".join(handshake).encode())
        # 读响应头
        resp = b""
        while b"\r\n\r\n" not in resp:
            chunk = sock.recv(4096)
            if not chunk:
                raise RuntimeError("ws handshake failed: connection closed")
            resp += chunk
        head, _, leftover = resp.partition(b"\r\n\r\n")
        if not head.startswith(b"HTTP/1.1 101 "):
            first_line = head.split(b"\r\n")[0].decode(errors="replace")
            raise RuntimeError(f"ws handshake failed: {first_line}")
        # 响应头之后可能已经跟着第一帧（HA 的 auth_required），保留给帧读取用
        pending = bytearray(leftover)
        
        def _recv_exact(n):
            """精确读满 n 字节（TCP recv 不保证一次到齐）"""
            buf = b""
            while len(buf) < n:
                if pending:
                    take = min(n - len(buf), len(pending))
                    buf += bytes(pending[:take])
                    del pending[:take]
                    continue
                chunk = sock.recv(n - len(buf))
                if not chunk:
                    raise RuntimeError("ws connection closed mid-frame")
                buf += chunk
            return buf

        def recv_frame():
            """收完整帧，处理分片、ping、close"""
            payload = b""
            fin = False
            while not fin:
                head1, head2 = struct.unpack("!BB", _recv_exact(2))
                fin = (head1 & 0x80) != 0
                opcode = head1 & 0x0F
                masked = (head2 & 0x80) != 0
                length = head2 & 0x7F
                if length == 126:
                    length = struct.unpack("!H", _recv_exact(2))[0]
                elif length == 127:
                    length = struct.unpack("!Q", _recv_exact(8))[0]
                mask = _recv_exact(4) if masked else b""
                data = _recv_exact(length) if length > 0 else b""
                if masked:
                    data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
                # 处理控制帧
                if opcode == 0x8:
                    raise RuntimeError("ws connection closed by server")
                elif opcode == 0x9:
                    # 回pong
                    pong_head = struct.pack("!BB", 0x8A, len(data))
                    pong_mask = random.getrandbits(32).to_bytes(4, "big")
                    pong_data = bytes(b ^ pong_mask[i % 4] for i, b in enumerate(data))
                    sock.sendall(pong_head + pong_mask + pong_data)
                    continue
                elif opcode == 0xA:
                    continue  # 忽略pong
                elif opcode not in (0x1, 0x0):
                    raise RuntimeError(f"unsupported ws opcode {opcode}")
                payload += data
            return payload.decode("utf-8", "replace")
        
        def send_frame(data):
            """发文本帧，带掩码"""
            payload = data.encode("utf-8")
            length = len(payload)
            head = bytearray()
            head.append(0x81)  # FIN + 文本帧
            mask_bit = 0x80
            if length < 126:
                head.append(mask_bit | length)
            elif length < 65536:
                head.append(mask_bit | 126)
                head.extend(struct.pack("!H", length))
            else:
                head.append(mask_bit | 127)
                head.extend(struct.pack("!Q", length))
            mask = random.getrandbits(32).to_bytes(4, "big")
            head.extend(mask)
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
            sock.sendall(head + payload)
        
        # 鉴权流程
        hello = json.loads(recv_frame())
        if hello.get("type") != "auth_required":
            raise RuntimeError("expected auth_required")
        send_frame(json.dumps({"type": "auth", "access_token": ha_token()}))
        auth_resp = json.loads(recv_frame())
        if auth_resp.get("type") != "auth_ok":
            raise RuntimeError(f"auth failed: {auth_resp.get('message', 'unknown')}")
        
        # 发送请求
        results = {}
        req_id = 1
        req_map = {}
        for t in types:
            req_map[req_id] = t
            send_frame(json.dumps({"id": req_id, "type": t}))
            req_id += 1
        
        # 收结果
        start_time = time.time()
        while len(results) < len(types) and (time.time() - start_time) < 15:
            msg = json.loads(recv_frame())
            if msg.get("type") == "result":
                msg_id = msg.get("id")
                if msg_id in req_map:
                    if not msg.get("success", False):
                        raise RuntimeError(f"request {req_map[msg_id]} failed: {msg.get('error', {}).get('message', 'unknown')}")
                    results[msg_id] = msg.get("result")
        if len(results) != len(types):
            raise RuntimeError("timed out waiting for ws responses")
        # 发close帧
        close_frame = struct.pack("!BBH", 0x88, 0x02, 1000)
        sock.sendall(close_frame)
        # 按输入顺序返回结果
        return [results[i+1] for i in range(len(types))]
    finally:
        try:
            sock.close()
        except Exception:
            pass

def ha_states():
    try:
        return _ha_states_with(ha_token())
    except Exception:
        ha_at["token"] = ""  # token 失效，重换一次
        return _ha_states_with(ha_token())

def _ha_states_with(at):
    req = urllib.request.Request(ha_base() + "/api/states",
                                 headers={"Authorization": "Bearer " + at})
    with urllib.request.urlopen(req, timeout=8) as r:
        return json.loads(r.read().decode())

def filter_entities(states):
    out = []
    for e in states:
        eid = e.get("entity_id", "")
        dom = eid.split(".", 1)[0]
        st = e.get("state", "")
        if st in ("unavailable", "unknown"):
            continue
        attrs = e.get("attributes", {})
        if dom == "sensor":
            if attrs.get("device_class") not in SENSOR_CLASSES:
                continue
        elif dom not in TOGGLE_DOMAINS and dom != "climate":
            continue
        ent = {"entity_id": eid, "name": attrs.get("friendly_name", eid),
                "domain": dom, "state": st}
        if dom == "sensor":
            ent["device_class"] = attrs.get("device_class", "")
        # 附加device_id（如果存在）
        if "device_id" in attrs:
            ent["device_id"] = attrs["device_id"]
        out.append(ent)
    out.sort(key=lambda x: x["entity_id"])
    return out

def ha_entity_registry():
    """获取HA实体注册表（含device_id映射）"""
    try:
        at = ha_token()
        req = urllib.request.Request(ha_base() + "/api/config/entity_registry",
                                    headers={"Authorization": "Bearer " + at})
        with urllib.request.urlopen(req, timeout=8) as r:
            return json.loads(r.read().decode())
    except Exception:
        # REST失败，走WebSocket兜底
        try:
            return _ws_ha_call(["config/entity_registry/list"])[0]
        except Exception:
            raise RuntimeError("failed to get entity registry")

def ha_devices():
    """获取HA设备列表"""
    try:
        at = ha_token()
        req = urllib.request.Request(ha_base() + "/api/config/devices",
                                    headers={"Authorization": "Bearer " + at})
        with urllib.request.urlopen(req, timeout=8) as r:
            devices = json.loads(r.read().decode())
            # 简化格式：仅保留device_id和name
            return [{"device_id": d["id"], "name": d["name_by_user"] or d["name"]} for d in devices]
    except Exception:
        # REST失败，走WebSocket兜底
        try:
            devices = _ws_ha_call(["config/device_registry/list"])[0]
            return [{"device_id": d["id"], "name": d.get("name_by_user") or d.get("name", "")} for d in devices]
        except Exception:
            raise RuntimeError("failed to get devices")

def build_entities_payload():
    """构造包含entities和devices的返回 payload"""
    try:
        states = ha_states()
    except Exception as e:
        return {"ok": False, "error": str(e)}
    ents = filter_entities(states)
    try:
        devices = ha_devices()
        # 从实体注册表补全device_id（HA states attributes不一定带device_id）
        try:
            registry = ha_entity_registry()
            reg_map = {r["entity_id"]: r["device_id"] for r in registry if r.get("device_id")}
            for ent in ents:
                if ent["entity_id"] in reg_map:
                    ent["device_id"] = reg_map[ent["entity_id"]]
        except Exception:
            # registry失败，忽略device_id补全
            pass
        return {"ok": True, "entities": ents, "devices": devices}
    except Exception:
        # devices/registry失败，返回空devices列表且实体不带device_id
        for ent in ents:
            ent.pop("device_id", None)
        return {"ok": True, "entities": ents, "devices": []}

# ---------------- Settings HTTP Handler（多端通用） ----------------
SETTINGS_DIR = os.path.dirname(os.path.abspath(__file__))

def _read_asset(name):
    """设置页静态资源（settings.html / settings.js 与本文件同目录）"""
    with open(os.path.join(SETTINGS_DIR, name), "r", encoding="utf-8") as f:
        return f.read()

class SettingsHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def _send(self, code, ctype, body, extra=None):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if extra:
            for k, v in extra.items():
                self.send_header(k, v)
        self.end_headers()
        try:
            self.wfile.write(body)
        except Exception:
            pass
    def _json(self, code, obj):
        self._send(code, "application/json; charset=utf-8",
                   json.dumps(obj, ensure_ascii=False).encode("utf-8"))
    def _gateway_mode(self):
        """请求是否经由 fnOS 统一网关（Unix Socket + X-Trim-* 身份头）。"""
        return bool(os.environ.get("SOLUNE_GATEWAY_PREFIX")) or bool(os.environ.get("SOLUNE_WEB_SOCKET"))

    def _gateway_user(self):
        uid = str(self.headers.get("X-Trim-Userid", "")).strip()
        return bool(uid) and len(uid) <= 32 and uid.isdigit()

    def _loopback(self):
        if self._gateway_mode():
            # 网关已校验 NAS 登录态；这里只确认身份头存在且合法
            return self._gateway_user()
        if os.environ.get("SOLUNE_WEBUI_PUBLIC") == "1":
            return True
        try:
            return self.client_address[0] in ("127.0.0.1", "::1")
        except Exception:
            return False

    def _allowed_write(self):
        """写操作权限：网关模式要求管理员；直连/桌面模式沿用本地回环判断。"""
        if self._gateway_mode():
            return self._gateway_user() and str(self.headers.get("X-Trim-Isadmin", "")).strip().lower() == "true"
        return self._loopback()

    def _allowed_read(self):
        """管理面读权限：网关模式同样要求管理员（设置页/实体名单/主机配置/令牌状态）。"""
        return self._allowed_write()

    def mirror_html(self):
        """宿主子类可覆盖该方法实现自定义 fallback 页面"""
        self._json(404, {"ok": False, "error": "not found"})

    def do_GET(self):
        p = urllib.parse.urlparse(self.path).path
        if p.endswith("/ping") or p.endswith("/healthz"):
            self._send(200, "text/plain", b"ok"); return
        # ---- 管理面：默认仅限回环来源 ----
        if p.endswith("/settings"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "local only"}); return
            try:
                body = _read_asset("settings.html").encode()
            except OSError:
                self._json(500, {"ok": False, "error": "settings.html missing"}); return
            self._send(200, "text/html; charset=utf-8", body); return
        if p.endswith("/settings.js"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "local only"}); return
            try:
                body = _read_asset("settings.js").encode()
            except OSError:
                self._json(404, {"ok": False, "error": "settings.js missing"}); return
            self._send(200, "application/javascript; charset=utf-8", body); return
        if p.endswith("/api/config"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "local only"}); return
            body = {"ok": True, "config": read_cfg(),
                    "favorites": read_list(FAV_FILE),
                    "hidden": read_list(HID_FILE)}
            body.update(self.config_extra())
            self._json(200, body); return
        if p.endswith("/api/entities"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "local only"}); return
            try:
                self._json(200, build_entities_payload())
            except Exception as e:
                self._json(200, {"ok": False, "error": str(e)})
            return
        if p.endswith("/api/hosts/test"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "local only"}); return
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            url = (q.get("url", [""])[0]).strip()
            self._json(200, probe_host(url)); return
        if p.endswith("/api/token"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            self._json(200, {"ok": True, "configured": token_configured()}); return
        if p.endswith("/api/hosts"):
            if not self._allowed_read():
                self._json(403, {"ok": False, "error": "local only"}); return
            hs = read_hosts()
            for h in hs:
                h["kind"] = derive_kind(h["url"])
            self._json(200, {"ok": True, "hosts": hs}); return
        # 其余路径走 mirror_html 回调
        self.mirror_html()

    def config_extra(self):
        """GET /api/config 的宿主附加字段（如实体屏背光）；无屏平台默认无"""
        return {}

    def on_config_saved(self, old_cfg, new_cfg):
        """保存后钩子：有本地显示效果的平台覆盖（fnOS 应用旋转/背光）；无屏平台保持 no-op"""
        pass

    def screen_off(self):
        """关闭屏幕（fnOS 覆盖为 DPMS off；无屏平台 no-op）"""
        return False

    def screen_on(self):
        """重新打开屏幕（fnOS 覆盖为恢复背光；无屏平台 no-op）"""
        return False

    def ui_close(self):
        """关闭本项目界面显示、回到系统默认显示（fnOS 覆盖为停止应用；无屏平台 no-op）"""
        return False

    def ui_open(self):
        """重新开启界面显示（fnOS 覆盖为重新拉起显示进程；无屏平台 no-op）"""
        return False

    def display_info(self):
        """当前显示状态（无屏平台：始终已开启且未熄屏）"""
        return {"active": True, "screen_off": False, "brightness": 0}

    def _post_display_json(self, ok):
        """写操作返回 {ok, display}，前端据此直接更新按钮状态，无需再等一次 /api/config。"""
        body = {"ok": ok}
        try:
            body["display"] = self.display_info()
        except Exception:
            pass
        self._json(200, body)

    def do_POST(self):
        u = urllib.parse.urlparse(self.path)
        if u.path.endswith("/api/ui/close"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                ok = bool(self.ui_close())
            except Exception:
                ok = False
            self._post_display_json(ok); return
        if u.path.endswith("/api/ui/open"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                ok = bool(self.ui_open())
            except Exception:
                ok = False
            self._post_display_json(ok); return
        if u.path.endswith("/api/screen/off"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                ok = bool(self.screen_off())
            except Exception:
                ok = False
            self._post_display_json(ok); return
        if u.path.endswith("/api/screen/on"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                ok = bool(self.screen_on())
            except Exception:
                ok = False
            self._post_display_json(ok); return
        if u.path.endswith("/api/config"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                n = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(n) if n > 0 else b""
                data = json.loads(raw.decode("utf-8"))
            except Exception:
                self._json(400, {"ok": False, "error": "bad json"}); return
            if not isinstance(data, dict):
                self._json(400, {"ok": False, "error": "bad body"}); return
            cfg = sanitize_cfg(data.get("config") if isinstance(data.get("config"), dict) else {})
            old = read_cfg()
            favs = [str(x) for x in (data.get("favorites") or []) if str(x).strip()]
            hids = [str(x) for x in (data.get("hidden") or []) if str(x).strip()]
            try:
                save_cfg(cfg, favs, hids)
            except Exception as e:
                self._json(500, {"ok": False, "error": str(e)}); return
            self.on_config_saved(old, cfg)
            # HA 地址/令牌相关配置变了：清掉实体接口缓存，下一次请求按新配置重连
            ha_at["token"] = ""
            ha_at["base"] = ""
            self._json(200, {"ok": True}); return
        if u.path.endswith("/api/token"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                n = int(self.headers.get("Content-Length", "0"))
            except Exception:
                n = 0
            if n <= 0 or n > 8192:
                self._json(400, {"ok": False, "error": "token too large or empty"}); return
            try:
                raw = self.rfile.read(n)
                data = json.loads(raw.decode("utf-8"))
            except Exception:
                self._json(400, {"ok": False, "error": "bad json"}); return
            tok = data.get("token") if isinstance(data, dict) else None
            if not valid_token(tok):
                self._json(400, {"ok": False, "error": "invalid token"}); return
            try:
                save_token(tok.strip())
            except Exception:
                self._json(500, {"ok": False, "error": "failed to save token"}); return
            ha_at["token"] = ""
            ha_at["base"] = ""
            self._json(200, {"ok": True, "configured": True}); return
        if u.path.endswith("/api/hosts"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"}); return
            try:
                n = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(n) if n > 0 else b""
                data = json.loads(raw.decode("utf-8"))
            except Exception:
                self._json(400, {"ok": False, "error": "bad json"}); return
            if not isinstance(data, dict):
                self._json(400, {"ok": False, "error": "bad body"}); return
            hosts = sanitize_hosts(data.get("hosts") if isinstance(data.get("hosts"), list) else [])
            try:
                save_hosts(hosts)
            except Exception as e:
                self._json(500, {"ok": False, "error": str(e)}); return
            self._json(200, {"ok": True, "hosts": hosts}); return
        # 其余路径走 mirror_html 回调
        self.mirror_html()

class Server(ThreadingHTTPServer):
    daemon_threads = True

def make_server(bind, port):
    return Server((bind, port), SettingsHandler)
