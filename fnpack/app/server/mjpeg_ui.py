#!/usr/bin/env python3
"""昼夕 Solune —— fnOS 内嵌网页（JPEG 轮询，适配 /cgi/ThirdParty 反代）
X 显示 :1 --scrot 逐帧--> 最新 JPEG 缓存
网页：<img> 定时轮询 frame.jpg（普通短请求，过 nginx/CGI 不会被 buffering 卡）
点击/拖动：POST input -> xdotool 注入 :1
设置页：GET /settings（左配置右预览），GET/POST /api/config，GET /api/entities
仅依赖 python3 + scrot（缺则 PIL 兜底）+ xdotool。
"""
import argparse, glob, json, math, os, subprocess, threading, time, urllib.parse, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

latest = {"jpeg": None, "seq": 0, "req": 0, "done": 0}
cond = threading.Condition()
VW = VH = 0
DISPLAY = ":99"

# ---------------- 运行期配置路径（与 cmd/main 导出的 env 一致） ----------------
CFG_FILE = os.environ.get("SOLUNE_CONFIG_FILE", "/var/apps/solune/var/solune.json")
FAV_FILE = os.environ.get("SOLUNE_FAVORITES_FILE", "/var/apps/solune/var/kiosk_favorites")
HID_FILE = os.environ.get("SOLUNE_HIDDEN_FILE", "/var/apps/solune/var/kiosk_hidden")
HOSTS_FILE = os.environ.get("SOLUNE_HOSTS_FILE", "/var/apps/solune/var/kiosk_hosts")
TOKEN_FILE = os.environ.get("SOLUNE_TOKEN_FILE", "/var/apps/solune/var/ha_refresh_token")
HA_URL = os.environ.get("SOLUNE_HA_URL", "http://127.0.0.1:8123").rstrip("/")

PAGE_KEYS = ("info", "devices", "resources", "life", "monitor")
TOGGLE_DOMAINS = ("switch", "input_boolean", "fan", "humidifier", "media_player", "cover", "light")
SENSOR_CLASSES = ("temperature", "humidity", "power", "energy", "battery", "illuminance",
                  "carbon_dioxide", "pm25", "voltage", "current")
ROTATIONS = (0, 90, 180, 270)
X_ROTATE = {0: "normal", 90: "left", 180: "inverted", 270: "right"}
# 触摸设备坐标变换矩阵：必须与屏幕旋转一致，否则触控坐标会错位/像失灵
X_TOUCH_MATRIX = {
    0: "1 0 0 0 1 0 0 0 1",
    90: "0 -1 1 1 0 0 0 0 1",
    180: "-1 0 1 0 -1 1 0 0 1",
    270: "0 1 0 -1 0 1 0 0 1",
}

def default_cfg():
    return {"pages": {k: True for k in PAGE_KEYS}, "rotate_seconds": 0, "refresh_seconds": 4,
            "rotation": 0, "brightness": 0, "auto_brightness": False}

def sanitize_cfg(c):
    """与 Rust 侧 SoluneCfg::sanitize 完全一致。"""
    cfg = default_cfg()
    if isinstance(c, dict):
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

# ---------------- 资源监控主机（与 Rust load_hosts 的 `名称|URL` 行格式一致） ----------------
# URL 两种数据源（Glances 支持已移除，2026-12-18）：
#   http(s)://（或旧写法 beszel+http://） → 自写 solagent，GET / 即回 beszel info JSON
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
        # 自写 solagent（含旧 beszel+http:// 前缀）：GET 根路径即回 beszel JSON
        http_url = url[len("beszel+"):] if url.startswith("beszel+") else url
        req = urllib.request.Request(http_url)
        with urllib.request.urlopen(req, timeout=4) as r:
            return _info_row(json.loads(r.read().decode("utf-8", "replace")))
    except Exception:
        return {"ok": True, "online": False}

# ---------------- 屏幕旋转 / 背光（设置页保存时立即生效） ----------------
def display_output():
    """当前 X 显示上第一个 connected（优先 primary）的输出名。"""
    try:
        out = subprocess.run(["xrandr"], env=dict(os.environ), stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, timeout=4).stdout.decode("utf-8", "replace")
    except Exception:
        return ""
    first = ""
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1] == "connected":
            if "primary" in parts:
                return parts[0]
            first = first or parts[0]
    return first

def apply_rotation(deg):
    if deg not in X_ROTATE:
        deg = 0
    name = display_output()
    if not name:
        return False
    try:
        ok = subprocess.run(["xrandr", "--output", name, "--rotate", X_ROTATE[deg]],
                            env=dict(os.environ), stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, timeout=6).returncode == 0
        if ok:
            apply_touch_rotation(deg)
        return ok
    except Exception:
        return False

def touch_input_names():
    """触摸屏/触控笔在 XInput 中的设备名（按 sysfs 设备名匹配，含 maXTouch 数字器与 Stylus）。"""
    names = []
    for p in sorted(glob.glob("/sys/class/input/event*/device/name")):
        try:
            n = open(p, encoding="utf-8", errors="replace").read().strip()
        except Exception:
            continue
        low = n.lower()
        if ("touch" in low or "digitizer" in low or "maxtouch" in low) and n not in names:
            names.append(n)
    if not names:
        return []
    try:
        out = subprocess.run(["xinput", "list", "--name-only"], env=dict(os.environ),
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                             timeout=4).stdout.decode("utf-8", "replace")
        available = {line.strip() for line in out.splitlines() if line.strip()}
        names = [n for n in names if n in available]
    except Exception:
        pass
    return names

def apply_touch_rotation(deg):
    m = X_TOUCH_MATRIX.get(deg)
    if not m:
        return False
    names = touch_input_names()
    if not names:
        return False
    ok = True
    for name in names:
        try:
            r = subprocess.run(["xinput", "set-prop", name, "Coordinate Transformation Matrix"] + m.split(),
                               env=dict(os.environ), stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=4)
            ok = ok and r.returncode == 0
        except Exception:
            ok = False
    return ok

def backlight_nodes():
    for d in sorted(glob.glob("/sys/class/backlight/*")):
        p = os.path.join(d, "brightness")
        if os.path.exists(p):
            return p, os.path.join(d, "max_brightness")
    return "", ""

def backlight_pct():
    p, m = backlight_nodes()
    if not p:
        return 0
    try:
        mx = max(1, int(open(m).read().strip()))
        cur = int(open(p).read().strip())
        return max(1, min(100, int(round(cur * 100.0 / mx))))
    except Exception:
        return 0

def apply_brightness(pct):
    p, m = backlight_nodes()
    if not p:
        return False
    try:
        pct = max(1, min(100, int(pct)))
        mx = max(1, int(open(m).read().strip()))
        val = max(1, min(mx, int(round(mx * pct / 100.0))))
        with open(p, "w", encoding="ascii") as f:
            f.write(str(val))
        return True
    except Exception:
        return False

def apply_display(cfg):
    apply_rotation(cfg.get("rotation", 0))
    if cfg.get("brightness", 0) > 0:
        apply_brightness(cfg["brightness"])

# ---------------- 光线传感器自动亮度 ----------------
def als_lux():
    """读取 HID 传感器 ALS 的环境光（lux）；找不到传感器返回 None。"""
    try:
        names = sorted(glob.glob("/sys/bus/iio/devices/iio:device*/name"))
        for namep in names:
            try:
                if open(namep, encoding="utf-8", errors="replace").read().strip() != "als":
                    continue
                d = os.path.dirname(namep)
                raw = float(open(os.path.join(d, "in_illuminance_raw")).read().strip())
                scalep = os.path.join(d, "in_illuminance_scale")
                scale = float(open(scalep).read().strip()) if os.path.exists(scalep) else 1.0
                return max(0.0, raw * scale)
            except Exception:
                continue
    except Exception:
        pass
    return None

def lux_to_pct(lux):
    """环境光 → 背光百分比（1→~25%，100→~62%，1000→~85%）。"""
    lux = max(0.0, min(5000.0, float(lux)))
    pct = 15.0 + 70.0 * (math.log10(lux + 1.0) / 3.0)
    return int(max(8, min(100, round(pct))))

def brightness_sensor_loop():
    ema = None
    last_written = -1
    last_ts = 0.0
    while True:
        time.sleep(2.0)
        try:
            if not read_cfg().get("auto_brightness"):
                ema = None
                last_written = -1
                continue
            lux = als_lux()
            if lux is None:
                continue
            pct = lux_to_pct(lux)
            ema = float(pct) if ema is None else (ema * 0.7 + pct * 0.3)
            target = int(round(ema))
            now = time.time()
            if (last_written < 0 or abs(target - last_written) >= 3) and now - last_ts >= 5.0:
                if apply_brightness(target):
                    last_written = target
                    last_ts = now
        except Exception:
            pass

# ---------------- HA 实体列表（设置页名单用） ----------------
ha_at = {"token": ""}

def ha_token():
    if ha_at["token"]:
        return ha_at["token"]
    with open(TOKEN_FILE, "r", encoding="utf-8") as f:
        rt = f.read().strip()
    if not rt:
        raise RuntimeError("empty refresh token")
    body = urllib.parse.urlencode({
        "grant_type": "refresh_token", "refresh_token": rt,
        "client_id": HA_URL + "/",
    }).encode()
    req = urllib.request.Request(HA_URL + "/auth/token", data=body, method="POST")
    with urllib.request.urlopen(req, timeout=5) as r:
        ha_at["token"] = json.loads(r.read().decode())["access_token"]
    return ha_at["token"]

def ha_states():
    try:
        return _ha_states_with(ha_token())
    except Exception:
        ha_at["token"] = ""  # token 失效，重换一次
        return _ha_states_with(ha_token())

def _ha_states_with(at):
    req = urllib.request.Request(HA_URL + "/api/states",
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
        out.append({"entity_id": eid, "name": attrs.get("friendly_name", eid),
                    "domain": dom, "state": st})
    out.sort(key=lambda x: x["entity_id"])
    return out

# ---------------- 抓帧（scrot，缺则 PIL 兜底） ----------------
def producer(fps, quality):
    import tempfile
    tmp = os.path.join(tempfile.gettempdir(), "solune_frame_%d.jpg" % os.getpid())
    interval = 1.0 / max(1, fps)
    while True:
        # 按需抓帧：只有有人请求 frame.jpg（网页镜像/设置页预览）时才截图，
        # 无人查看时不空转 scrot，避免旧设备白白吃 CPU 让风扇提速。
        with cond:
            while latest["req"] <= latest["done"]:
                cond.wait(1.0)
            need = latest["req"]
        t0 = time.time()
        data = None
        try:
            # -z：关闭 scrot 每次截图后的 X bell（黑板蜂鸣器“嘀”声）
            subprocess.run(["scrot", "-z", "-o", "-q", str(quality), tmp],
                           env=dict(os.environ), stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=5)
        except FileNotFoundError:
            try:  # 本机无 scrot 时用 PIL（X11）；fnOS 仍走 scrot
                from PIL import ImageGrab
                ImageGrab.grab(xdisplay=DISPLAY).convert("RGB").save(
                    tmp, "JPEG", quality=quality)
            except Exception:
                pass
        except Exception:
            pass
        try:
            with open(tmp, "rb") as f:
                data = f.read()
        except Exception:
            pass
        with cond:
            if data and data[:2] == b"\xff\xd8":
                latest["jpeg"] = data
                latest["seq"] += 1
            latest["done"] = need
            cond.notify_all()
        dt = time.time() - t0
        if dt < interval:
            time.sleep(interval - dt)

def xdo(args):
    try:
        subprocess.Popen(["xdotool"] + args, env=dict(os.environ),
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except Exception:
        pass

HTML = r"""<!doctype html>
<html lang="zh-CN"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>昼夕 Solune</title>
<style>
html,body{margin:0;height:100%;background:#0b1020;overflow:hidden}
#wrap{position:fixed;inset:0;display:flex;align-items:center;justify-content:center;touch-action:none}
#v{width:100%;height:100%;object-fit:contain;cursor:pointer;-webkit-user-select:none;user-select:none;-webkit-touch-callout:none;background:#0b1020}
</style></head>
<body>
<div id="wrap"><img id="v" alt=""></div>
<script>
(function(){
  var VW=__VW__, VH=__VH__;
  // 资源基址：把当前页面当作目录（兼容带/不带尾斜杠，以及 /cgi/ThirdParty/.../index.cgi 前缀）
  var ROOT = location.pathname;
  if (ROOT.charAt(ROOT.length-1) !== '/') ROOT = ROOT.replace(/[^/]*$/, '');
  var wrap=document.getElementById('wrap'), v=document.getElementById('v');

  // JPEG 轮询刷新
  var interval = 160; // ms
  function tick(){
    var url = ROOT + 'frame.jpg?t=' + Date.now();
    var im = new Image();
    im.onload = function(){
      if(im.naturalWidth) VW=im.naturalWidth;
      if(im.naturalHeight) VH=im.naturalHeight;
      v.src = im.src; setTimeout(tick, interval);
    };
    im.onerror = function(){ setTimeout(tick, 400); };
    im.src = url;
  }
  tick();

  // 坐标映射（考虑 contain 黑边）
  function map(cx,cy){
    var r=wrap.getBoundingClientRect();
    var s=Math.min(r.width/VW, r.height/VH);
    var dw=VW*s, dh=VH*s;
    var ox=r.left+(r.width-dw)/2, oy=r.top+(r.height-dh)/2;
    var x=(cx-ox)/s, y=(cy-oy)/s;
    if(x<0||y<0||x>VW||y>VH) return null;
    return [Math.round(x),Math.round(y)];
  }
  var drag=false, lastSend=0;
  function post(t,x,y){ fetch(ROOT+'input?t='+t+'&x='+x+'&y='+y,{method:'POST',keepalive:true}).catch(function(){}); }
  wrap.addEventListener('pointerdown',function(e){ var p=map(e.clientX,e.clientY); if(!p) return; drag=true; try{wrap.setPointerCapture(e.pointerId);}catch(_){} e.preventDefault(); post('down',p[0],p[1]); });
  wrap.addEventListener('pointermove',function(e){ if(!drag) return; var now=performance.now(); if(now-lastSend<40) return; lastSend=now; var p=map(e.clientX,e.clientY); if(!p) return; e.preventDefault(); post('move',p[0],p[1]); });
  function end(e){ if(!drag) return; drag=false; var p=map(e.clientX,e.clientY); post('up', p?p[0]:-1, p?p[1]:-1); e.preventDefault(); }
  wrap.addEventListener('pointerup',end);
  wrap.addEventListener('pointercancel',end);
  window.addEventListener('contextmenu',function(e){e.preventDefault();});
})();
</script>
</body></html>"""

SETTINGS_DIR = os.path.dirname(os.path.abspath(__file__))

def _read_asset(name):
    """设置页静态资源（settings.html / settings.js 与本文件同目录）"""
    with open(os.path.join(SETTINGS_DIR, name), "r", encoding="utf-8") as f:
        return f.read()

class H(BaseHTTPRequestHandler):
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
    def _loopback(self):
        return self.client_address[0] in ("127.0.0.1", "::1")

    def do_GET(self):
        p = urllib.parse.urlparse(self.path).path
        if p.endswith("/frame.jpg") or p.endswith("/frame"):
            with cond:
                latest["req"] += 1
                need = latest["req"]
                cond.notify_all()
                deadline = time.time() + 1.5
                while latest["done"] < need:
                    left = deadline - time.time()
                    if left <= 0:
                        break
                    cond.wait(left)
                j = latest["jpeg"]
            if j is None:
                self._send(503, "text/plain; charset=utf-8", b"no frame yet"); return
            self._send(200, "image/jpeg", j); return
        if p.endswith("/ping") or p.endswith("/healthz"):
            self._send(200, "text/plain", b"ok"); return
        # ---- 管理面：仅限回环来源（fnOS CGI 校验登录态后从 127.0.0.1 转发） ----
        if p.endswith("/settings"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
            try:
                body = _read_asset("settings.html").encode()
            except OSError:
                self._json(500, {"ok": False, "error": "settings.html missing"}); return
            self._send(200, "text/html; charset=utf-8", body); return
        if p.endswith("/settings.js"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
            try:
                body = _read_asset("settings.js").encode()
            except OSError:
                self._json(404, {"ok": False, "error": "settings.js missing"}); return
            self._send(200, "application/javascript; charset=utf-8", body); return
        if p.endswith("/api/config"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
            self._json(200, {"ok": True, "config": read_cfg(),
                             "favorites": read_list(FAV_FILE),
                             "hidden": read_list(HID_FILE),
                             "display": {"brightness": backlight_pct()}}); return
        if p.endswith("/api/entities"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
            try:
                self._json(200, {"ok": True, "entities": filter_entities(ha_states())})
            except Exception as e:
                self._json(200, {"ok": False, "error": str(e)})
            return
        if p.endswith("/api/hosts/test"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            url = (q.get("url", [""])[0]).strip()
            self._json(200, probe_host(url)); return
        if p.endswith("/api/hosts"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
            hs = read_hosts()
            for h in hs:
                h["kind"] = derive_kind(h["url"])
            self._json(200, {"ok": True, "hosts": hs}); return
        # 其它一律当镜像页（兼容 /、/index.html、/index.cgi、/index.cgi/ 及带前缀）
        body = HTML.replace("__VW__", str(VW)).replace("__VH__", str(VH)).encode()
        self._send(200, "text/html; charset=utf-8", body); return

    def do_POST(self):
        u = urllib.parse.urlparse(self.path); q = urllib.parse.parse_qs(u.query)
        if u.path.endswith("/api/config"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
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
            if cfg["rotation"] != old["rotation"]:
                apply_rotation(cfg["rotation"])
            if cfg["brightness"] > 0 and cfg["brightness"] != old["brightness"]:
                apply_brightness(cfg["brightness"])
            self._json(200, {"ok": True}); return
        if u.path.endswith("/api/hosts"):
            if not self._loopback():
                self._json(403, {"ok": False, "error": "local only"}); return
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
        if not u.path.endswith("/input"):
            self._json(404, {"ok": False}); return
        t = q.get("t", ["tap"])[0]
        try: x = int(q.get("x",["0"])[0]); y = int(q.get("y",["0"])[0])
        except Exception: x = y = 0
        if x >= 0 and y >= 0:
            if t == "down": xdo(["mousemove", str(x), str(y), "mousedown", "1"])
            elif t == "move": xdo(["mousemove", str(x), str(y)])
            elif t == "up": xdo(["mousemove", str(x), str(y), "mouseup", "1"])
            else: xdo(["mousemove", str(x), str(y), "click", "1"])
        else:
            xdo(["mouseup", "1"])
        self._send(204, "text/plain", b"")

class Server(ThreadingHTTPServer):
    daemon_threads = True

def main():
    global VW, VH, DISPLAY
    ap = argparse.ArgumentParser()
    ap.add_argument("--display", default=os.environ.get("DISPLAY", ":99"))
    ap.add_argument("--size", default="1366x768")
    ap.add_argument("--port", type=int, default=6080)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--fps", type=int, default=10)
    ap.add_argument("--quality", type=int, default=70)
    a = ap.parse_args()
    DISPLAY = a.display
    os.environ["DISPLAY"] = a.display
    VW, VH = [int(v) for v in a.size.lower().split("x")]
    apply_display(read_cfg())
    threading.Thread(target=producer, args=(a.fps, a.quality), daemon=True).start()
    threading.Thread(target=brightness_sensor_loop, daemon=True).start()
    httpd = Server((a.bind, a.port), H)
    print(f"solune-web on {a.bind}:{a.port} disp={a.display} size={a.size} fps={a.fps} (jpeg-poll, settings ok)", flush=True)
    httpd.serve_forever()

if __name__ == "__main__":
    main()
