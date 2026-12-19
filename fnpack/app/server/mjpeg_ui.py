#!/usr/bin/env python3
"""昼夕 Solune —— fnOS 内嵌网页（JPEG 轮询，适配 /cgi/ThirdParty 反代）
X 显示 :1 --scrot 逐帧--> 最新 JPEG 缓存
网页：<img> 定时轮询 frame.jpg（普通短请求，过 nginx/CGI 不会被 buffering 卡）
点击/拖动：POST input -> xdotool 注入 :1
设置页：GET /settings（左配置右预览），GET/POST /api/config，GET /api/entities
仅依赖 python3 + scrot（缺则 PIL 兜底）+ xdotool。
"""
import argparse, glob, json, math, os, subprocess, threading, time, urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import sys

# 动态import core：先同目录，再仓库根webui
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', '..', 'webui'))
import solune_settings_core as core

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

def display_modes():
    """返回 (当前分辨率, 可用分辨率列表)，取自 xrandr 首个 connected 输出。"""
    name = display_output()
    modes, current = [], ""
    if not name:
        return current, modes
    try:
        out = subprocess.run(["xrandr", "--query"], env=dict(os.environ), stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, timeout=4).stdout.decode("utf-8", "replace")
    except Exception:
        return current, modes
    in_out = False
    for line in out.splitlines():
        if not in_out:
            if line.startswith(name + " "):
                in_out = True
                for tok in line.split():
                    if "x" in tok and "+" in tok:
                        current = tok.split("+")[0]
                continue
            continue
        if not line.startswith(" "):
            break
        toks = line.strip().split()
        if not toks or "x" not in toks[0]:
            continue
        m = toks[0]
        if m not in modes:
            modes.append(m)
        if any("*" in t for t in toks[1:]):
            current = m
    return current, modes

def apply_resolution(res):
    """应用分辨率：空字符串=显示器自动/最佳；否则必须是 xrandr 可用模式。"""
    name = display_output()
    if not name:
        return False
    res = (res or "").strip().lower()
    if res == "":
        cmd = ["xrandr", "--output", name, "--auto"]
    else:
        _, modes = display_modes()
        if res not in modes:
            return False
        cmd = ["xrandr", "--output", name, "--mode", res]
    try:
        return subprocess.run(cmd, env=dict(os.environ), stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=6).returncode == 0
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
    apply_resolution(cfg.get("resolution", ""))
    apply_rotation(cfg.get("rotation", 0))
    if cfg.get("brightness", 0) > 0:
        apply_brightness(cfg["brightness"])

# ---------------- 屏幕休眠（DPMS 关屏 + 空闲超时） ----------------
def dpms_force(off):
    """DPMS 立即关屏/开屏；任何 X 输入都会自动唤醒屏幕。"""
    try:
        cmd = ["xset", "dpms", "force", "off" if off else "on"]
        return subprocess.run(cmd, env=dict(os.environ), stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=3).returncode == 0
    except Exception:
        return False

def x_idle_ms():
    """距最近一次 X 输入的空闲毫秒数；xprintidle 不可用时返回 None。"""
    try:
        r = subprocess.run(["xprintidle"], env=dict(os.environ), stdout=subprocess.PIPE,
                           stderr=subprocess.DEVNULL, timeout=2)
        if r.returncode == 0:
            return int(r.stdout.decode().strip())
    except Exception:
        pass
    return None

def screen_power_loop():
    """按配置的空闲超时触发 DPMS 关屏；输入唤醒后允许下次再次计时。"""
    was_off = False
    warned = False
    while True:
        time.sleep(1.0)
        try:
            timeout = int(core.read_cfg().get("screen_timeout", 0) or 0)
            if timeout <= 0:
                was_off = False
                continue
            idle = x_idle_ms()
            if idle is None:
                if not warned:
                    print("screen timeout: xprintidle not available", flush=True)
                    warned = True
                continue
            if was_off and idle < 800:
                was_off = False
            if not was_off and idle >= timeout * 1000:
                if dpms_force(True):
                    was_off = True
        except Exception:
            pass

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
            if not core.read_cfg().get("auto_brightness"):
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
#v{width:100%;height:100%;object-fit:contain;cursor:none;-webkit-user-select:none;user-select:none;-webkit-touch-callout:none;background:#0b1020}
@media (hover: hover) and (pointer: fine){#v{cursor:pointer}}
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



class Handler(core.SettingsHandler):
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

    def mirror_html(self):
        return HTML.replace("__VW__", str(VW)).replace("__VH__", str(VH)).encode()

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
        super().do_GET()

    def on_config_saved(self, old_cfg, new_cfg):
        """保存后把显示变更应用到实体屏（恢复旧版内联行为）"""
        try:
            if new_cfg.get("resolution", "") != old_cfg.get("resolution", ""):
                apply_resolution(new_cfg.get("resolution", ""))
            if new_cfg["rotation"] != old_cfg["rotation"]:
                apply_rotation(new_cfg["rotation"])
            if new_cfg["brightness"] > 0 and new_cfg["brightness"] != old_cfg["brightness"]:
                apply_brightness(new_cfg["brightness"])
        except Exception:
            pass

    def config_extra(self):
        """GET /api/config 的平台附加字段：实体屏当前背光百分比"""
        cur, modes = display_modes()
        return {"display": {"brightness": backlight_pct(), "resolution": cur, "modes": modes}}

    def screen_off(self):
        """关闭实体屏（DPMS off），轻触屏幕或点击预览即可唤醒"""
        return dpms_force(True)

    def ui_close(self):
        """关闭本项目界面显示：稍后停止 fnOS 应用，屏幕回到系统默认显示（VT1）。
        延迟执行是为了先让 /api/ui/close 的 HTTP 响应返回；应用停止后可在应用中心重新启动。"""
        try:
            subprocess.Popen(
                ["bash", "-c", "sleep 1; /usr/local/bin/appcenter-cli stop solune"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                start_new_session=True,
            )
            return True
        except Exception:
            return False

    def do_POST(self):
        u = urllib.parse.urlparse(self.path); q = urllib.parse.parse_qs(u.query)
        if u.path.endswith("/input"):
            t = q.get("t", ["tap"])[0]
            try: x = int(q.get("x",["0"])[0]); y = int(q.get("y",["0"])[0])
            except Exception: x = y = 0
            if t == "wheel":
                # 滚轮注入：先移指针到目标点（滚轮作用于指针下窗口），再 click 4/5；
                # s=步数，正=向下滚，负=向上滚；无按下态，卡片上也能滚
                try: n = int(q.get("s", ["0"])[0])
                except Exception: n = 0
                if n:
                    cmd = ["mousemove", str(x), str(y)]
                    for _ in range(min(abs(n), 12)):
                        cmd += ["click", "5" if n > 0 else "4"]
                    xdo(cmd)
                self._send(204, "text/plain", b"")
                return
            if x >= 0 and y >= 0:
                if t == "down": xdo(["mousemove", str(x), str(y), "mousedown", "1"])
                elif t == "move": xdo(["mousemove", str(x), str(y)])
                elif t == "up": xdo(["mousemove", str(x), str(y), "mouseup", "1"])
                else: xdo(["mousemove", str(x), str(y), "click", "1"])
            else:
                xdo(["mouseup", "1"])
            self._send(204, "text/plain", b"")
            return
        super().do_POST()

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
    apply_display(core.read_cfg())
    threading.Thread(target=producer, args=(a.fps, a.quality), daemon=True).start()
    threading.Thread(target=brightness_sensor_loop, daemon=True).start()
    threading.Thread(target=screen_power_loop, daemon=True).start()
    httpd = Server((a.bind, a.port), Handler)
    print(f"solune-web on {a.bind}:{a.port} disp={a.display} size={a.size} fps={a.fps} (jpeg-poll, settings ok)", flush=True)
    httpd.serve_forever()

if __name__ == "__main__":
    main()
