#!/usr/bin/env python3
"""昼夕 Solune —— fnOS 网页设置/镜像服务

两种运行模式：
- kms（fnOS 应用默认）：Rust 看板直接走 KMS/DRM 输出，本进程只提供统一网关入口
  （Unix Socket：`/app/solune/...`）。预览帧由 Rust 通过 IPC 编码成 JPEG；
  点击/拖动/滚轮通过 IPC 回灌到实体屏。
- x11（兼容旧部署）：X 显示 + scrot 抓帧 + xdotool 注入，监听 TCP 端口。

设置页：GET /settings，GET/POST /api/config，GET /api/entities，
GET /api/hosts，GET/POST /api/token，POST /input。
"""
import argparse, glob, json, math, os, socket, subprocess, sys, threading, time, urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from socketserver import ThreadingMixIn, UnixStreamServer

# 动态 import core：先同目录，再仓库根 webui
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', '..', 'webui'))
import solune_settings_core as core

latest = {"jpeg": None, "seq": 0, "req": 0, "done": 0}
cond = threading.Condition()
frame_lock = threading.Lock()
status_lock = threading.Lock()
ui_open_lock = threading.Lock()
status_cache = {"ts": 0.0, "data": {}}
VW = VH = 0
DISPLAY = ":99"
KMS = False

# ---------------- 运行期配置路径（与 cmd/main 导出的 env 一致） ----------------
CFG_FILE = os.environ.get("SOLUNE_CONFIG_FILE", "/var/apps/solune/var/solune.json")
FAV_FILE = os.environ.get("SOLUNE_FAVORITES_FILE", "/var/apps/solune/var/kiosk_favorites")
HID_FILE = os.environ.get("SOLUNE_HIDDEN_FILE", "/var/apps/solune/var/kiosk_hidden")
HOSTS_FILE = os.environ.get("SOLUNE_HOSTS_FILE", "/var/apps/solune/var/kiosk_hosts")
TOKEN_FILE = os.environ.get("SOLUNE_TOKEN_FILE", "/var/apps/solune/var/ha_refresh_token")
HA_URL = os.environ.get("SOLUNE_HA_URL", "http://127.0.0.1:8123").rstrip("/")
IPC_SOCK = os.environ.get("SOLUNE_IPC_SOCK", "")
FRAME_FILE = os.environ.get("SOLUNE_FRAME_FILE", "/var/apps/solune/var/run/frame.jpg")
GATEWAY_PREFIX = os.environ.get("SOLUNE_GATEWAY_PREFIX", "")
WEB_SOCK = os.environ.get("SOLUNE_WEB_SOCKET", "")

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


# ---------------- 与 Rust 看板的 IPC ----------------
def ipc(cmd, timeout=1.5):
    """向 Rust 发出单行命令并读取单行回复；失败返回 None（不抛异常）。"""
    if not IPC_SOCK or not os.path.exists(IPC_SOCK):
        return None
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        s.connect(IPC_SOCK)
        try:
            s.sendall((cmd + "\n").encode("utf-8"))
            buf = b""
            while b"\n" not in buf and len(buf) < 4096:
                chunk = s.recv(1024)
                if not chunk:
                    break
                buf += chunk
        finally:
            s.close()
        line = buf.split(b"\n", 1)[0].decode("utf-8", "replace").strip()
        return line or None
    except Exception:
        return None


def ipc_ok(cmd):
    r = ipc(cmd)
    return bool(r and r.split(" ", 1)[0] == "ok")


def kms_status():
    """Rust 显示状态（尺寸/模式/亮度）；IPC 短暂失败时返回最近一次缓存。"""
    r = ipc("status")
    if r:
        try:
            d = json.loads(r)
            if d.get("ok"):
                with status_lock:
                    status_cache["ts"] = time.time()
                    status_cache["data"] = d
                return d
        except Exception:
            pass
    with status_lock:
        return dict(status_cache["data"])


def display_active():
    """KMS 显示进程当前是否在跑（IPC 能否正常应答）。"""
    reap_display_procs()
    if not KMS:
        return True
    r = ipc("status")
    if not r:
        return False
    try:
        return bool(json.loads(r).get("ok"))
    except Exception:
        return False


display_procs = []


def reap_display_procs():
    """回收本进程拉起的看板子进程，避免其退出后留下僵尸进程（会被误判为仍在运行）。"""
    for p in list(display_procs):
        try:
            if p.poll() is not None:
                display_procs.remove(p)
        except Exception:
            display_procs.remove(p)


def display_pid_file():
    """看板 PID 文件路径（与 cmd/main 的 PID_SOLUNE 一致）。"""
    return os.environ.get("SOLUNE_PID_FILE") or os.path.join(
        os.path.dirname(IPC_SOCK), "solune.pid")


def pid_alive(pid):
    """进程是否存活且不是僵尸（/proc/<pid>/stat 状态 Z 视为已退出）。"""
    if not pid or pid <= 0:
        return False
    try:
        with open("/proc/%d/stat" % pid, encoding="ascii", errors="replace") as f:
            state = f.read().rsplit(")", 1)[1].split()[0]
        return state != "Z"
    except Exception:
        return False


def display_starting():
    """PID 文件里的看板进程是否仍在（正在初始化、IPC 尚未就绪时也算在跑）。"""
    try:
        with open(display_pid_file(), encoding="ascii") as f:
            pid = int(f.read().strip())
    except Exception:
        return False
    if not pid_alive(pid):
        return False
    # 只认看板自身进程，避免 PID 复用到无关进程时误判（僵尸进程 cmdline 为空，同样落在这里）
    try:
        with open("/proc/%d/cmdline" % pid, "rb") as f:
            return b"solune" in f.read()
    except Exception:
        return False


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
    if KMS:
        # KMS 模式下旋转由 Rust 读取配置后自行重启应用；此处无需额外动作
        return True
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
    """返回 (当前分辨率, 可用分辨率列表)。"""
    if KMS:
        st = kms_status()
        modes = st.get("modes") or []
        cur = st.get("resolution") or ""
        return cur, list(modes)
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
    """应用分辨率：空字符串=显示器自动/最佳；否则必须是可用模式。KMS 模式由 Rust 自行重启。"""
    if KMS:
        return True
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
    if KMS:
        return True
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
    """背光节点选择：与 Rust detect_panel 同口径同顺序——
    优先可写且带 bl_power 的节点，其次首个可写亮度节点，最后首个存在的节点。"""
    nodes = sorted(glob.glob("/sys/class/backlight/*"))
    first_writable = ""
    first_any = ""
    for d in nodes:
        p = os.path.join(d, "brightness")
        if not os.path.exists(p):
            continue
        m = os.path.join(d, "max_brightness")
        if not first_any:
            first_any = (p, m)
        if os.access(p, os.W_OK):
            if not first_writable:
                first_writable = (p, m)
            bp = os.path.join(d, "bl_power")
            if os.path.exists(bp) and os.access(bp, os.W_OK):
                return p, m
    return first_writable or first_any or ("", "")


def read_sysfs(path):
    """读 sysfs 文本节点（去空白），读取失败返回空串；用 with 关闭句柄。"""
    try:
        with open(path, encoding="ascii", errors="replace") as f:
            return f.read().strip()
    except Exception:
        return ""


def backlight_pct():
    p, m = backlight_nodes()
    if KMS and p:
        # 面板背光可写时，真实亮度由 sysfs 决定（Rust 输出时不再二次压暗）
        try:
            mx = max(1, int(read_sysfs(m)))
            cur = int(read_sysfs(p))
            return max(1, min(100, int(round(cur * 100.0 / mx))))
        except Exception:
            pass
    if KMS:
        st = kms_status()
        try:
            return int(st.get("brightness") or 0)
        except Exception:
            return 0
    if not p:
        return 0
    try:
        mx = max(1, int(read_sysfs(m)))
        cur = int(read_sysfs(p))
        return max(1, min(100, int(round(cur * 100.0 / mx))))
    except Exception:
        return 0


def apply_brightness(pct):
    if KMS:
        try:
            pct = max(1, min(100, int(pct)))
        except Exception:
            return False
        return ipc_ok("brightness %d" % pct)
    p, m = backlight_nodes()
    if not p:
        return False
    try:
        pct = max(1, min(100, int(pct)))
        mx = max(1, int(read_sysfs(m)))
        val = max(1, min(mx, int(round(mx * pct / 100.0))))
        with open(p, "w", encoding="ascii") as f:
            f.write(str(val))
        return True
    except Exception:
        return False


def panel_power_get():
    """面板背光是否已断开（bl_power 非 0 视为关）；无节点返回 None。
    看板显示进程未运行时，屏幕开关直接读写 sysfs（solune 属 video 组）。"""
    p, _ = backlight_nodes()
    if not p:
        return None
    v = read_sysfs(os.path.join(os.path.dirname(p), "bl_power"))
    if not v:
        return None
    return v != "0"


def panel_power_set(on):
    p, _ = backlight_nodes()
    if not p:
        return False
    try:
        with open(os.path.join(os.path.dirname(p), "bl_power"), "w", encoding="ascii") as f:
            f.write("0" if on else "4")
        return True
    except Exception:
        return False


def apply_display(cfg):
    if KMS:
        return
    apply_resolution(cfg.get("resolution", ""))
    apply_rotation(cfg.get("rotation", 0))
    if cfg.get("brightness", 0) > 0:
        apply_brightness(cfg["brightness"])


# ---------------- 屏幕休眠（X11: DPMS + 空闲超时；KMS: Rust 负责空闲息屏） ----------------
def dpms_force(off):
    """关闭/开启屏幕；KMS 模式下由 Rust 输出黑屏，任意输入唤醒。"""
    if KMS:
        if off:
            return ipc_ok("screen_off")
        return True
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
    """按配置的空闲超时触发 DPMS 关屏；输入唤醒后允许下次再次计时（仅 X11）。"""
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
            # KMS 下显示参数变更会重启看板并把亮度重置为配置值：以看板实际亮度为准，偏差达到阈值即重写
            cur = kms_status().get("brightness") if KMS else None
            drift = cur is not None and abs(target - int(cur)) >= 3
            if (last_written < 0 or abs(target - last_written) >= 3 or drift) and now - last_ts >= 5.0:
                if apply_brightness(target):
                    last_written = target
                    last_ts = now
        except Exception:
            pass


# ---------------- 抓帧（仅 X11；KMS 由 Rust IPC 提供 JPEG） ----------------
def producer(fps, quality):
    import tempfile
    tmp = os.path.join(tempfile.gettempdir(), "solune_frame_%d.jpg" % os.getpid())
    interval = 1.0 / max(1, fps)
    while True:
        # 按需抓帧：只有有人请求 frame.jpg（网页镜像/设置页预览）时才截图
        with cond:
            while latest["req"] <= latest["done"]:
                cond.wait(1.0)
            need = latest["req"]
        t0 = time.time()
        data = None
        try:
            subprocess.run(["scrot", "-z", "-o", "-q", str(quality), tmp],
                           env=dict(os.environ), stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=5)
        except FileNotFoundError:
            try:  # 本机无 scrot 时用 PIL（X11）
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
  // 资源基址：把当前页面当作目录（兼容带/不带尾斜杠，以及统一网关前缀）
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

    def log_message(self, *a):
        pass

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

    def _strip_prefix(self):
        """统一网关可能带前缀转发；本地直连时可能已经剥掉，两种都兼容。"""
        if not GATEWAY_PREFIX:
            return
        u = urllib.parse.urlsplit(self.path)
        path = u.path
        if path == GATEWAY_PREFIX:
            path = "/"
        elif path.startswith(GATEWAY_PREFIX + "/"):
            path = path[len(GATEWAY_PREFIX):] or "/"
        else:
            return
        self.path = urllib.parse.urlunsplit(("", "", path, u.query, ""))

    def mirror_html(self):
        vw, vh = VW, VH
        if KMS:
            st = kms_status()
            try:
                vw = int(st.get("frame_w") or vw)
                vh = int(st.get("frame_h") or vh)
            except Exception:
                pass
        body = HTML.replace("__VW__", str(vw)).replace("__VH__", str(vh)).encode()
        self._send(200, "text/html; charset=utf-8", body)

    def _kms_frame(self):
        r = ipc("frame")
        if r and r.startswith("ok"):
            try:
                with open(FRAME_FILE, "rb") as f:
                    data = f.read()
                if data[:2] == b"\xff\xd8":
                    with frame_lock:
                        latest["jpeg"] = data
                    self._send(200, "image/jpeg", data)
                    return
            except Exception:
                pass
        with frame_lock:
            j = latest["jpeg"]
        if j:
            self._send(200, "image/jpeg", j)
        else:
            self._send(503, "text/plain; charset=utf-8", b"no frame yet")

    def do_GET(self):
        self._strip_prefix()
        p = urllib.parse.urlparse(self.path).path
        if p.endswith("/ping") or p.endswith("/healthz"):
            self._send(200, "text/plain", b"ok")
            return
        # 统一网关模式下，镜像页/预览帧也要求管理员（non-gateway 的 X11 模式保持原行为）
        if self._gateway_mode() and not self._allowed_read():
            self._json(403, {"ok": False, "error": "需要管理员权限"})
            return
        if KMS and p in ("", "/", "/index.html"):
            # 统一网关入口（/app/solune）直接进入设置页；镜像页在 /app/solune/mirror
            loc = (GATEWAY_PREFIX.rstrip("/") + "/settings") if GATEWAY_PREFIX else "/settings"
            self._send(302, "text/plain; charset=utf-8", b"", {"Location": loc})
            return
        if p.endswith("/frame.jpg") or p.endswith("/frame"):
            if KMS:
                self._kms_frame()
                return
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
                self._send(503, "text/plain; charset=utf-8", b"no frame yet")
                return
            self._send(200, "image/jpeg", j)
            return
        super().do_GET()

    def on_config_saved(self, old_cfg, new_cfg):
        """保存后把显示变更应用到实体屏（KMS 由 Rust 配置热读自行处理）"""
        if KMS:
            return
        try:
            if new_cfg.get("resolution", "") != old_cfg.get("resolution", ""):
                apply_resolution(new_cfg.get("resolution", ""))
            if new_cfg["rotation"] != old_cfg["rotation"]:
                apply_rotation(new_cfg["rotation"])
            if new_cfg["brightness"] > 0 and new_cfg["brightness"] != old_cfg["brightness"]:
                apply_brightness(new_cfg["brightness"])
        except Exception:
            pass

    def display_info(self):
        """当前显示状态：背光/模式/可用屏幕 + 显示进程是否在跑 + 是否熄屏。"""
        if KMS:
            st = kms_status()
            active = display_active()
            if active:
                screen_off = bool(st.get("screen_off"))
            else:
                # 看板显示进程不在时，屏幕开关直接控制面板背光，状态以 sysfs 为准
                screen_off = bool(panel_power_get())
            cur = st.get("resolution") or ""
            modes = list(st.get("modes") or [])
            return {
                "brightness": backlight_pct(),
                "resolution": cur,
                "modes": modes,
                "screen": st.get("screen") or "",
                "screens": st.get("screens") or [],
                "active": active,
                "screen_off": screen_off,
            }
        cur, modes = display_modes()
        return {"brightness": backlight_pct(), "resolution": cur,
                "modes": modes, "screen": "", "screens": [],
                "active": True, "screen_off": False}

    def config_extra(self):
        """GET /api/config 的平台附加字段：实体屏当前背光 / 模式列表 / 可用屏幕（KMS）"""
        return {"display": self.display_info()}

    def screen_off(self):
        """关闭实体屏：显示进程在跑时由 Rust 呈现黑帧并断开面板背光；不在跑时直接断背光。"""
        if KMS and not display_active():
            return panel_power_set(False)
        return dpms_force(True)

    def screen_on(self):
        """重新打开实体屏：显示进程在跑时由 Rust 恢复背光并重绘；不在跑时直接写 sysfs。"""
        if KMS:
            if display_active():
                return ipc_ok("screen_on")
            return panel_power_set(True)
        try:
            return subprocess.run(["xset", "dpms", "force", "on"], env=dict(os.environ),
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                  timeout=3).returncode == 0
        except Exception:
            return False

    def ui_close(self):
        """关闭本项目界面显示：KMS 下只停 Rust 显示进程（恢复控制台显示），网页设置保持运行，
        可在设置页用「开启界面显示」重新拉起，应用中心状态不会卡在已启动。"""
        if KMS:
            ok = ipc_ok("quit")
            # 等显示进程真正退出（IPC 不再应答）再返回，避免紧接着点「开启界面显示」时撞上旧进程
            for _ in range(30):
                if not display_active():
                    break
                time.sleep(0.1)
            return ok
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

    def ui_open(self):
        """重新开启界面显示：KMS 下显示进程不在时按当前配置拉起 solune。

        串行化请求并按 PID 文件判活：并发/重复点击只拉起一个看板进程。"""
        if not KMS:
            return False
        with ui_open_lock:
            if display_active() or display_starting():
                return True
            exe = os.path.join(os.path.dirname(os.path.abspath(__file__)), "solune")
            if not os.path.exists(exe):
                return False
            try:
                p = subprocess.Popen([exe], cwd=os.path.dirname(exe), start_new_session=True)
            except Exception:
                return False
            display_procs.append(p)
            try:
                with open(display_pid_file(), "w", encoding="ascii") as f:
                    f.write("%d\n" % p.pid)
            except Exception:
                pass
            # 等 IPC 就绪（KMS 初始化 + Slint 启动）
            for _ in range(150):
                if p.poll() is not None:
                    return False
                if display_active():
                    return True
                time.sleep(0.1)
            return False

    def do_POST(self):
        self._strip_prefix()
        # 统一网关模式下所有 POST 都是写操作：与 do_GET 一样先统一要求管理员，
        # 避免非接口路径落到镜像页兜底；此时未读请求体，关闭连接以免后续请求错位
        if self._gateway_mode() and not self._allowed_write():
            self.close_connection = True
            self._json(403, {"ok": False, "error": "需要管理员权限"})
            return
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        if u.path.endswith("/input"):
            if not self._allowed_write():
                self._json(403, {"ok": False, "error": "forbidden"})
                return
            t = q.get("t", ["tap"])[0]
            try:
                x = int(q.get("x", ["0"])[0])
                y = int(q.get("y", ["0"])[0])
            except Exception:
                x = y = 0
            if KMS:
                if t not in ("tap", "down", "move", "up", "wheel"):
                    self._send(400, "text/plain; charset=utf-8", b"bad input type")
                    return
                try:
                    n = int(q.get("s", ["0"])[0])
                except Exception:
                    n = 0
                ipc("input %s %d %d %d" % (t, x, y, n))
                self._send(204, "text/plain", b"")
                return
            if t == "wheel":
                try:
                    n = int(q.get("s", ["0"])[0])
                except Exception:
                    n = 0
                if n:
                    cmd = ["mousemove", str(x), str(y)]
                    for _ in range(min(abs(n), 12)):
                        cmd += ["click", "5" if n > 0 else "4"]
                    xdo(cmd)
                self._send(204, "text/plain", b"")
                return
            if x >= 0 and y >= 0:
                if t == "down":
                    xdo(["mousemove", str(x), str(y), "mousedown", "1"])
                elif t == "move":
                    xdo(["mousemove", str(x), str(y)])
                elif t == "up":
                    xdo(["mousemove", str(x), str(y), "mouseup", "1"])
                else:
                    xdo(["mousemove", str(x), str(y), "click", "1"])
            else:
                xdo(["mouseup", "1"])
            self._send(204, "text/plain", b"")
            return
        super().do_POST()


class Server(ThreadingHTTPServer):
    daemon_threads = True


class KmsServer(ThreadingMixIn, UnixStreamServer):
    daemon_threads = True


def main():
    global VW, VH, DISPLAY, KMS, IPC_SOCK, FRAME_FILE, GATEWAY_PREFIX, WEB_SOCK
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", default=os.environ.get("SOLUNE_DISPLAY_MODE", "auto"),
                    choices=["auto", "kms", "x11"])
    ap.add_argument("--ipc", default="")
    ap.add_argument("--frame-file", default="")
    ap.add_argument("--sock", default="")
    ap.add_argument("--gateway-prefix", default="")
    ap.add_argument("--display", default=os.environ.get("DISPLAY", ":99"))
    ap.add_argument("--size", default="1366x768")
    ap.add_argument("--port", type=int, default=6080)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--fps", type=int, default=10)
    ap.add_argument("--quality", type=int, default=70)
    a = ap.parse_args()

    if a.ipc:
        IPC_SOCK = a.ipc
    if a.frame_file:
        FRAME_FILE = a.frame_file
    if a.sock:
        WEB_SOCK = a.sock
    if a.gateway_prefix:
        GATEWAY_PREFIX = a.gateway_prefix
    if a.mode == "kms":
        KMS = True
    elif a.mode == "auto":
        KMS = (os.environ.get("SOLUNE_DISPLAY_MODE") == "kms" or bool(IPC_SOCK) or bool(WEB_SOCK))
    else:
        KMS = False
    if KMS:
        os.environ["SOLUNE_GATEWAY_PREFIX"] = GATEWAY_PREFIX
        os.environ["SOLUNE_WEB_SOCKET"] = WEB_SOCK

    try:
        VW, VH = [int(v) for v in a.size.lower().split("x")]
    except Exception:
        VW, VH = 1366, 768

    if KMS:
        st = kms_status()
        if st:
            try:
                VW = int(st.get("frame_w") or VW)
                VH = int(st.get("frame_h") or VH)
            except Exception:
                pass
        threading.Thread(target=brightness_sensor_loop, daemon=True).start()
        if not WEB_SOCK:
            print("solune-web: KMS 模式需要 --sock 或 SOLUNE_WEB_SOCKET", file=sys.stderr, flush=True)
            sys.exit(1)
        parent = os.path.dirname(WEB_SOCK)
        if parent:
            os.makedirs(parent, exist_ok=True)
        try:
            if os.path.exists(WEB_SOCK):
                os.unlink(WEB_SOCK)
        except OSError:
            pass
        # bind 发生在构造函数内：创建前收紧 umask，避免 socket 先以默认权限暴露再 chmod
        old_umask = os.umask(0o077)
        try:
            httpd = KmsServer(WEB_SOCK, Handler)
        finally:
            os.umask(old_umask)
        try:
            os.chmod(WEB_SOCK, 0o600)
        except OSError:
            pass
        print("solune-web: KMS gateway socket=%s prefix=%s ipc=%s frame=%dx%d" % (
            WEB_SOCK, GATEWAY_PREFIX, IPC_SOCK, VW, VH), flush=True)
        httpd.serve_forever()
        return

    DISPLAY = a.display
    os.environ["DISPLAY"] = a.display
    apply_display(core.read_cfg())
    threading.Thread(target=producer, args=(a.fps, a.quality), daemon=True).start()
    threading.Thread(target=brightness_sensor_loop, daemon=True).start()
    threading.Thread(target=screen_power_loop, daemon=True).start()
    httpd = Server((a.bind, a.port), Handler)
    print(f"solune-web on {a.bind}:{a.port} disp={a.display} size={a.size} fps={a.fps} (jpeg-poll, settings ok)",
          flush=True)
    httpd.serve_forever()


if __name__ == "__main__":
    main()
