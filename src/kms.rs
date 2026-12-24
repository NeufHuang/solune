//! KMS/DRM + libinput 平台后端（仅 `feature = "kms"` 的 fnOS 包构建启用）。
//!
//! - 非 root：直接通过 DRM dumb buffer + page flip 输出到内置屏，无需 Xorg/openbox/root。
//! - libinput（path 模式，不依赖 udev/libseat）读取触摸屏、触摸板、鼠标。
//! - 为 Python 设置页/镜像提供 Unix socket IPC：
//!   `input down|move|up|tap|wheel X Y [S]` / `frame` / `brightness N` /
//!   `screen_off` / `status` / `quit`。
//!
//! 界面始终按“逻辑方向”渲染到 `buf`（旋转 90/270 时逻辑宽高与物理宽高互换），
//! 输出时再旋转/调光拷贝进物理帧缓冲；JPEG 预览直接取逻辑缓冲，不应用亮度。

use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{connector, crtc, framebuffer, Device as ControlDevice, Event, PageFlipFlags};
use drm::Device as BasicDevice;
use i_slint_core::graphics::Rgb8Pixel;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    EventLoopProxy, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{PhysicalSize, WindowSize};

const CARD_MODE: DrmFourcc = DrmFourcc::Xrgb8888;

// ---------------------------------------------------------------------------
// 跨线程共享状态
// ---------------------------------------------------------------------------

struct WakeFd {
    fd: OwnedFd,
}

impl WakeFd {
    fn new() -> std::io::Result<Self> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }
    fn wake(&self) {
        let v: u64 = 1;
        unsafe {
            libc::write(self.fd.as_raw_fd(), &v as *const u64 as *const libc::c_void, 8);
        }
    }
    fn drain(&self) {
        let mut v: u64 = 0;
        unsafe {
            libc::read(self.fd.as_raw_fd(), &mut v as *mut u64 as *mut libc::c_void, 8);
        }
    }
}

struct FrameState {
    seq: u64,
    wanted: bool,
    w: u32,
    h: u32,
    result: String,
}

struct Shared {
    start: Instant,
    wake: Arc<WakeFd>,
    brightness: AtomicI32, // 1..=100
    screen_timeout: AtomicI64,
    screen_off: AtomicBool,
    last_input_ms: AtomicU64,
    present_dirty: AtomicBool,
    frame: Mutex<FrameState>,
    frame_cv: Condvar,
    frame_path: String,
    ipc_path: String,
    rotation: AtomicU32,
    allowed_modes: Mutex<Vec<String>>,
    chosen_resolution: String,
    /// 配置 `resolution` 留空（自动）时对应的模式，初始化时记录
    auto_resolution: String,
    /// 本卡所有 connected 屏幕（供设置页「首选屏幕」下拉）
    screens: Vec<crate::dispsel::Screen>,
    /// 实际选中的屏幕 id（status 里回显，并标 current）
    chosen_screen: String,
    /// 配置请求的首选屏幕（空=自动）；apply_config 比对它决定是否 re-exec
    requested_screen: String,
    phys_w: u32,
    phys_h: u32,
    logical_w: u32,
    logical_h: u32,
    scale: f32,
    /// 面板背光 sysfs 亮度节点（可写时走硬件调光；仅 video 组可写，见 udev 规则）
    panel_brightness: Option<String>,
    /// 面板背光电源节点（bl_power：0 开 / 4 关）
    panel_bl_power: Option<String>,
    panel_max: i64,
}

impl Shared {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    /// 记录一次输入；返回 true 表示屏幕原本处于熄屏，本次输入只用于唤醒。
    fn touch_input(&self) -> bool {
        self.last_input_ms.store(self.now_ms(), Ordering::Relaxed);
        let was_off = self.screen_off.swap(false, Ordering::Relaxed);
        if was_off {
            self.present_dirty.store(true, Ordering::Relaxed);
        }
        self.wake.wake();
        was_off
    }

    /// 面板硬件亮度（1..=100）。只有 sysfs 可写时才会启用（见 detect_panel）。
    fn set_panel_brightness(&self, pct: i32) {
        let Some(path) = self.panel_brightness.as_deref() else {
            return;
        };
        let pct = pct.clamp(1, 100) as i64;
        let value = ((self.panel_max * pct + 50) / 100).clamp(1, self.panel_max);
        let _ = write_sysfs(path, value);
    }

    /// 面板背光电源：关屏时真正断背光（黑帧只是软件压暗），唤醒再打开。
    fn set_panel_power(&self, on: bool) {
        let Some(path) = self.panel_bl_power.as_deref() else {
            return;
        };
        let _ = write_sysfs(path, if on { 0 } else { 4 });
    }
}

fn write_sysfs(path: &str, value: impl std::fmt::Display) -> bool {
    OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|mut f| write!(f, "{value}"))
        .is_ok()
}

fn panel_writable(path: &Path) -> bool {
    OpenOptions::new().write(true).open(path).is_ok()
}

/// 探测可写的面板背光节点：优先同时带 bl_power 的设备（能真正断背光），
/// 否则只做亮度控制。返回 (brightness 节点, bl_power 节点, max_brightness)。
fn detect_panel() -> (Option<String>, Option<String>, i64) {
    let mut fallback: Option<(String, i64)> = None;
    let Ok(rd) = std::fs::read_dir("/sys/class/backlight") else {
        return (None, None, 100);
    };
    // 按设备名排序：与设置页（Python backlight_nodes）同顺序选节点，多背光设备时不会各选一个
    let mut dirs: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        let bright = dir.join("brightness");
        if !panel_writable(&bright) {
            continue;
        }
        let max = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|m| *m > 0)
            .unwrap_or(100);
        let bl = dir.join("bl_power");
        if panel_writable(&bl) {
            return (
                Some(bright.to_string_lossy().into_owned()),
                Some(bl.to_string_lossy().into_owned()),
                max,
            );
        }
        if fallback.is_none() {
            fallback = Some((bright.to_string_lossy().into_owned(), max));
        }
    }
    match fallback {
        Some((b, max)) => (Some(b), None, max),
        None => (None, None, 100),
    }
}

#[derive(Clone)]
struct Proxy {
    tx: Arc<Mutex<Sender<Box<dyn FnOnce() + Send>>>>,
    wake: Arc<WakeFd>,
    quit: Arc<AtomicBool>,
}

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        self.quit.store(true, Ordering::SeqCst);
        self.wake.wake();
        Ok(())
    }
    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), slint::EventLoopError> {
        self.tx
            .lock()
            .unwrap()
            .send(event)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)?;
        self.wake.wake();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 主线程（UI 线程）状态
// ---------------------------------------------------------------------------

struct Card(std::fs::File);

impl AsFd for Card {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl BasicDevice for Card {}
impl ControlDevice for Card {}

struct DrmCtx {
    card: Card,
    crtc: crtc::Handle,
    connector: connector::Handle,
    fbs: [framebuffer::Handle; 2],
    dumb: [Option<drm::control::dumbbuffer::DumbBuffer>; 2],
    phys_w: u32,
    phys_h: u32,
    mode: drm::control::Mode,
    orig_fb: Option<framebuffer::Handle>,
    orig_mode: Option<drm::control::Mode>,
    orig_pos: (u32, u32),
    front: usize,
    modes: Vec<String>,
    auto_res: String,
    /// 本卡所有 connected 屏幕（供设置页「首选屏幕」下拉）
    screens: Vec<crate::dispsel::Screen>,
    /// 实际选中的屏幕 id
    chosen_screen: String,
}

impl DrmCtx {
    fn wait_flip(&self) {
        let fd = self.card.as_fd().as_raw_fd();
        let deadline = Instant::now() + Duration::from_millis(80);
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            let ms = remain.as_millis().min(i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let r = unsafe { libc::poll(&mut pfd, 1, ms.max(0)) };
            if r <= 0 {
                return;
            }
            match self.card.receive_events() {
                Ok(events) => {
                    let mut got = false;
                    for ev in events {
                        if matches!(ev, Event::PageFlip(_)) {
                            got = true;
                        }
                    }
                    if got {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    /// 把逻辑方向的缓冲旋转/调光后写入 DRM 帧缓冲并翻页。
    fn present(&mut self, buf: &[Rgb8Pixel], rotation: u32, brightness: i32, black: bool) {
        let back = 1 - self.front;
        let w = self.phys_w;
        let h = self.phys_h;
        let pitch = self.dumb[back]
            .as_ref()
            .map(|b| b.pitch() as usize)
            .unwrap_or(0);
        if pitch == 0 {
            return;
        }
        let len = pitch.saturating_mul(h as usize);
        {
            let Some(dumb) = self.dumb[back].as_mut() else {
                return;
            };
            let Ok(mut mapped) = self.card.map_dumb_buffer(dumb) else {
                return;
            };
            let mlen = mapped.len();
            let data = &mut mapped.as_mut()[..len.min(mlen)];
            if black {
                data.fill(0);
            } else {
                let b = brightness.clamp(1, 100) as u32;
                let mut lut = [0u8; 256];
                for (i, v) in lut.iter_mut().enumerate() {
                    *v = ((i as u32 * b + 50) / 100) as u8;
                }
                let transpose = rotation == 90 || rotation == 270;
                let lw = if transpose { h as usize } else { w as usize };
                for y in 0..h as usize {
                    let row = y * pitch;
                    for x in 0..w as usize {
                        let (lx, ly) = match rotation {
                            90 => (y, w as usize - 1 - x),
                            180 => (w as usize - 1 - x, h as usize - 1 - y),
                            270 => (h as usize - 1 - y, x),
                            _ => (x, y),
                        };
                        let px = buf
                            .get(ly * lw + lx)
                            .copied()
                            .unwrap_or(Rgb8Pixel::new(0, 0, 0));
                        let r = lut[px.r as usize];
                        let g = lut[px.g as usize];
                        let bl = lut[px.b as usize];
                        let v =
                            0xff00_0000u32 | ((r as u32) << 16) | ((g as u32) << 8) | bl as u32;
                        let off = row + x * 4;
                        if off + 4 <= data.len() {
                            data[off..off + 4].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                }
            }
        }
        let fb = self.fbs[back];
        match self
            .card
            .page_flip(self.crtc, fb, PageFlipFlags::EVENT, None)
        {
            Ok(()) => {
                self.wait_flip();
                self.front = back;
            }
            Err(e) => {
                eprintln!("solune: page flip 失败: {e}");
                if self
                    .card
                    .set_crtc(
                        self.crtc,
                        Some(fb),
                        (0, 0),
                        &[self.connector],
                        Some(self.mode),
                    )
                    .is_ok()
                {
                    self.front = back;
                }
            }
        }
    }

    fn restore(&mut self) {
        let _ = self.card.set_crtc(
            self.crtc,
            self.orig_fb,
            self.orig_pos,
            &[self.connector],
            self.orig_mode,
        );
        for fb in self.fbs {
            let _ = self.card.destroy_framebuffer(fb);
        }
        for d in self.dumb.iter_mut() {
            if let Some(d) = d.take() {
                let _ = self.card.destroy_dumb_buffer(d);
            }
        }
    }
}

struct UiState {
    window: Option<Rc<MinimalSoftwareWindow>>,
    drm: DrmCtx,
    buf: Vec<Rgb8Pixel>,
    logical_w: u32,
    logical_h: u32,
    scale: f32,
    rotation: u32,
    mouse: Option<(f32, f32)>,
    touches: Vec<(i32, (f32, f32))>,
    first_drawn: bool,
}

thread_local! {
    static UI: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

// ---------------------------------------------------------------------------
// 平台与事件循环
// ---------------------------------------------------------------------------

struct KmsPlatform {
    shared: Arc<Shared>,
    rx: RefCell<Option<Receiver<Box<dyn FnOnce() + Send>>>>,
    proxy: Proxy,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static RESTART_PAGE: AtomicI32 = AtomicI32::new(-1);
static SIGNAL_QUIT: AtomicBool = AtomicBool::new(false);
static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_sig: libc::c_int) {
    SIGNAL_QUIT.store(true, Ordering::SeqCst);
    let fd = SIGNAL_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        let v: u64 = 1;
        unsafe {
            libc::write(fd, &v as *const u64 as *const libc::c_void, 8);
        }
    }
}

fn install_signals(shared: &Shared) {
    SIGNAL_FD.store(shared.wake.fd.as_raw_fd(), Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
}

impl Platform for KmsPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        UI.with(|cell| {
            let mut st = cell.borrow_mut();
            let Some(st) = st.as_mut() else {
                return Err(PlatformError::Other("KMS 状态尚未初始化".into()));
            };
            if st.window.is_none() {
                let msw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
                msw.window()
                    .dispatch_event(WindowEvent::ScaleFactorChanged {
                        scale_factor: st.scale,
                    });
                msw.set_size(WindowSize::Physical(PhysicalSize::new(
                    st.logical_w, st.logical_h,
                )));
                st.mouse = Some((st.logical_w as f32 / 2.0, st.logical_h as f32 / 2.0));
                st.window = Some(msw);
            }
            Ok(st.window.clone().unwrap() as Rc<dyn WindowAdapter>)
        })
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let shared = self.shared.clone();
        let proxy = self.proxy.clone();
        let rx = self
            .rx
            .borrow_mut()
            .take()
            .ok_or_else(|| PlatformError::Other("KMS 事件循环不可重入".into()))?;

        start_ipc(shared.clone(), proxy.clone());
        let mut libinput = open_libinput();
        let mut next_input_scan = Instant::now() + Duration::from_secs(5);
        request_redraw();
        let mut panel_off = false;

        let mut quit = false;
        while !quit {
            if self.proxy.quit.load(Ordering::SeqCst) || SIGNAL_QUIT.load(Ordering::SeqCst) {
                break;
            }
            slint::platform::update_timers_and_animations();

            loop {
                match rx.try_recv() {
                    Ok(cb) => cb(),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        quit = true;
                        break;
                    }
                }
            }
            if quit {
                break;
            }

            // 定期重扫：应用启动后接入的鼠标/键盘/触摸设备也能使用
            if Instant::now() >= next_input_scan {
                next_input_scan = Instant::now() + Duration::from_secs(5);
                let n = libinput.rescan();
                if n > 0 {
                    eprintln!("solune: 新接入 {n} 个输入设备");
                }
            }
            let _ = libinput.li.dispatch();
            let mut n = 0;
            while let Some(ev) = libinput.li.next() {
                use input::event::EventTrait as _;
                // 拔出的设备从清单移除：重新插入（即使复用同一节点）后重扫会再次接入
                if let input::Event::Device(input::event::DeviceEvent::Removed(_)) = &ev {
                    let gone = format!("/dev/input/{}", ev.device().sysname());
                    libinput.added.retain(|a| *a != gone);
                }
                handle_input_event(ev, &shared);
                n += 1;
                if n > 512 {
                    break;
                }
            }

            // 空闲息屏
            let timeout = shared.screen_timeout.load(Ordering::Relaxed);
            if timeout > 0 && !shared.screen_off.load(Ordering::Relaxed) {
                let idle = shared
                    .now_ms()
                    .saturating_sub(shared.last_input_ms.load(Ordering::Relaxed));
                if idle >= (timeout as u64).saturating_mul(1000) {
                    shared.screen_off.store(true, Ordering::Relaxed);
                    shared.present_dirty.store(true, Ordering::Relaxed);
                }
            }

            // Slint 渲染（熄屏时先不重绘，唤醒后再补一帧）
            let screen_off_now = shared.screen_off.load(Ordering::Relaxed);
            let drawn = if screen_off_now {
                false
            } else {
                UI.with(|cell| {
                    let mut cell = cell.borrow_mut();
                    let Some(st) = cell.as_mut() else {
                        return false;
                    };
                    let UiState {
                        window,
                        buf,
                        logical_w,
                        first_drawn,
                        ..
                    } = st;
                    let Some(win) = window.as_ref() else {
                        return false;
                    };
                    let lw = *logical_w as usize;
                    let first = !*first_drawn;
                    let did = win.draw_if_needed(|renderer| {
                        renderer.render(&mut buf[..], lw);
                        if first {
                            // 首帧整屏绘制完成后改用复用缓冲：之后只重绘脏区，降低空闲 CPU 占用
                            renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                        }
                    });
                    if did && first {
                        *first_drawn = true;
                    }
                    did
                })
            };

            let black = shared.screen_off.load(Ordering::Relaxed);
            // 面板背光可写时由 sysfs 决定真实亮度，帧缓冲不再二次压暗；否则退回软件调光
            let brightness = if shared.panel_brightness.is_some() {
                100
            } else {
                shared.brightness.load(Ordering::Relaxed)
            };
            let dirty = shared.present_dirty.swap(false, Ordering::Relaxed);
            if drawn || dirty {
                UI.with(|cell| {
                    let mut cell = cell.borrow_mut();
                    let Some(st) = cell.as_mut() else { return };
                    st.drm.present(&st.buf, st.rotation, brightness, black);
                });
            }
            // 关屏/唤醒时同步面板背光电源（在黑色帧已呈现之后）
            if black != panel_off {
                shared.set_panel_power(!black);
                panel_off = black;
            }

            // 网页预览抓帧
            let frame_req = {
                let mut fs = shared.frame.lock().unwrap();
                if fs.wanted {
                    fs.wanted = false;
                    true
                } else {
                    false
                }
            };
            if frame_req {
                let (w, h, ok) = UI.with(|cell| {
                    let cell = cell.borrow();
                    let Some(st) = cell.as_ref() else {
                        return (0u32, 0u32, false);
                    };
                    let (w, h) = (st.logical_w, st.logical_h);
                    let ok = encode_frame(&st.buf, w, h, &shared.frame_path);
                    (w, h, ok)
                });
                let mut fs = shared.frame.lock().unwrap();
                fs.seq = fs.seq.wrapping_add(1);
                fs.w = w;
                fs.h = h;
                fs.result = if ok {
                    format!("ok {w} {h}")
                } else {
                    "err frame encode".to_string()
                };
                shared.frame_cv.notify_all();
            }

            let wait_ms = match slint::platform::duration_until_next_timer_update() {
                Some(d) => d.as_millis().min(500) as i32,
                None => 500,
            };
            let mut fds = [
                libc::pollfd {
                    fd: libinput.li.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: shared.wake.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, wait_ms.max(0)) };
            if n > 0 && (fds[1].revents & libc::POLLIN) != 0 {
                shared.wake.drain();
            }
        }

        // 恢复控制台显示，释放我们创建的帧缓冲
        UI.with(|cell| {
            let mut cell = cell.borrow_mut();
            if let Some(st) = cell.as_mut() {
                st.drm.restore();
            }
        });
        // 退出前恢复面板背光，避免带着关屏状态退出后系统显示也是黑的
        if panel_off {
            shared.set_panel_power(true);
        }
        Ok(())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(self.proxy.clone()))
    }
}

// ---------------------------------------------------------------------------
// 输入：libinput → Slint
// ---------------------------------------------------------------------------

struct DirectAccess;

impl input::LibinputInterface for DirectAccess {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let acc = flags & libc::O_ACCMODE;
        let read = acc != libc::O_WRONLY;
        let write = acc != libc::O_RDONLY;
        OpenOptions::new()
            .read(read)
            .write(write)
            .custom_flags(flags)
            .open(path)
            .map(OwnedFd::from)
            .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))
    }
    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(fd);
    }
}

/// path 模式下由本应用自己维护的输入设备清单（启动时扫描一次，之后每 5 秒重扫）。
struct InputDevices {
    li: input::Libinput,
    /// 已成功加入 libinput 的设备路径
    added: Vec<String>,
    /// 已记录过打开失败的设备路径（之后仍会重试，只是不再重复写日志）
    reported: Vec<String>,
}

impl InputDevices {
    /// 设备节点已消失的路径移出清单，再接入新出现的设备；返回本次新增的数量。
    fn rescan(&mut self) -> usize {
        let live: Vec<String> = std::fs::read_dir("/dev/input")
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        self.added.retain(|a| live.iter().any(|l| l == a));
        add_input_devices(&mut self.li, &mut self.added, &mut self.reported)
    }
}

/// 扫描 /dev/input/event* 并把尚未接入的设备加入 libinput；返回本次新增的数量。
fn add_input_devices(
    li: &mut input::Libinput,
    added: &mut Vec<String>,
    reported: &mut Vec<String>,
) -> usize {
    let mut n = 0usize;
    if let Ok(rd) = std::fs::read_dir("/dev/input") {
        let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if !name.starts_with("event") {
                continue;
            }
            let path = p.to_string_lossy().to_string();
            if added.iter().any(|a| a == &path) {
                continue;
            }
            match li.path_add_device(&path) {
                Some(_) => {
                    added.push(path.clone());
                    n += 1;
                }
                None => {
                    if reported.iter().any(|r| r == &path) {
                        continue;
                    }
                    reported.push(path.clone());
                    let nm = std::fs::read_to_string(
                        format!("/sys/class/input/{name}/device/name"),
                    )
                    .unwrap_or_default()
                    .to_lowercase();
                    if nm.contains("keyboard")
                        || nm.contains("touch")
                        || nm.contains("mouse")
                        || nm.contains("pad")
                        || nm.contains("digitizer")
                        || nm.contains("stylus")
                    {
                        eprintln!("solune: 无法打开输入设备 {path}（{nm}，可能缺少 input 组权限）");
                    }
                }
            }
        }
    }
    n
}

fn open_libinput() -> InputDevices {
    let mut li = input::Libinput::new_from_path(DirectAccess);
    let mut added = Vec::new();
    let mut reported = Vec::new();
    let n = add_input_devices(&mut li, &mut added, &mut reported);
    if n == 0 {
        eprintln!(
            "solune: 没有可用的输入设备（应用可能缺少 input 组权限），仅显示与网页输入可用；之后每 5 秒重扫"
        );
    } else {
        eprintln!("solune: 已接入 {n} 个输入设备");
    }
    InputDevices { li, added, reported }
}

fn normalize_rotation(r: u32) -> u32 {
    match r {
        90 | 180 | 270 => r,
        _ => 0,
    }
}

fn normalize_brightness(b: i32) -> i32 {
    if b <= 0 {
        100
    } else {
        b.clamp(1, 100)
    }
}

fn env_path(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn ui_scale_for(w: u32, h: u32) -> f32 {
    ((w as f64 / 1366.0).min(h as f64 / 768.0)).clamp(0.4, 4.0) as f32
}

fn request_redraw() {
    UI.with(|cell| {
        let st = cell.borrow();
        if let Some(st) = st.as_ref() {
            if let Some(w) = st.window.as_ref() {
                w.request_redraw();
            }
        }
    });
}

/// 物理坐标（DRM 横屏坐标）→ 逻辑方向像素坐标（旋转反变换）。
fn physical_to_logical(x: f64, y: f64, rotation: u32, pw: u32, ph: u32) -> (f32, f32) {
    let (lx, ly) = match rotation {
        90 => (y, pw as f64 - 1.0 - x),
        180 => (pw as f64 - 1.0 - x, ph as f64 - 1.0 - y),
        270 => (ph as f64 - 1.0 - y, x),
        _ => (x, y),
    };
    (lx as f32, ly as f32)
}

/// 物理方向上的相对位移 → 逻辑方向相对位移。
fn rotate_delta(dx: f64, dy: f64, rotation: u32) -> (f32, f32) {
    let (lx, ly) = match rotation {
        90 => (dy, -dx),
        180 => (-dx, -dy),
        270 => (-dy, dx),
        _ => (dx, dy),
    };
    (lx as f32, ly as f32)
}

fn dispatch_touch(id: i32, lx: f32, ly: f32, phase: i_slint_core::input::TouchPhase) {
    UI.with(|cell| {
        let st = cell.borrow();
        let Some(st) = st.as_ref() else { return };
        let Some(win) = st.window.as_ref() else { return };
        let pos = slint::LogicalPosition::new(lx / st.scale, ly / st.scale);
        win.window().dispatch_event(WindowEvent::internal(
            slint::platform::InternalEvent::Touch {
                id,
                position: i_slint_core::lengths::logical_point_from_api(pos),
                phase,
                event_time: None,
                history: Default::default(),
            },
        ));
    });
    request_redraw();
}

fn touch_set(st: &mut UiState, slot: i32, pos: (f32, f32)) {
    if let Some(e) = st.touches.iter_mut().find(|(s, _)| *s == slot) {
        e.1 = pos;
    } else {
        st.touches.push((slot, pos));
    }
}

fn touch_take(st: &mut UiState, slot: i32) -> (f32, f32) {
    if let Some(idx) = st.touches.iter().position(|(s, _)| *s == slot) {
        st.touches.remove(idx).1
    } else {
        (st.logical_w as f32 / 2.0, st.logical_h as f32 / 2.0)
    }
}

fn ui_geometry() -> (u32, u32, u32) {
    UI.with(|c| {
        let c = c.borrow();
        match c.as_ref() {
            Some(st) => (st.drm.phys_w, st.drm.phys_h, st.rotation),
            None => (1366, 768, 0),
        }
    })
}

fn handle_input_event(ev: input::Event, shared: &Shared) {
    if shared.touch_input() {
        // 熄屏时第一下输入只负责唤醒，不传给界面，避免误触
        return;
    }
    match ev {
        input::Event::Pointer(pe) => match pe {
            input::event::PointerEvent::Motion(m) => {
                update_pointer_motion(m.dx(), m.dy());
            }
            input::event::PointerEvent::MotionAbsolute(m) => {
                let (pw, ph, rot) = ui_geometry();
                let x = m.absolute_x_transformed(pw);
                let y = m.absolute_y_transformed(ph);
                let (lx, ly) = physical_to_logical(x, y, rot, pw, ph);
                set_pointer_abs(lx, ly);
            }
            input::event::PointerEvent::Button(b) => {
                let btn = match b.button() {
                    0x110 => PointerEventButton::Left,
                    0x111 => PointerEventButton::Right,
                    0x112 => PointerEventButton::Middle,
                    0x116 => PointerEventButton::Back,
                    0x115 => PointerEventButton::Forward,
                    _ => PointerEventButton::Other,
                };
                let pressed =
                    matches!(b.button_state(), input::event::pointer::ButtonState::Pressed);
                let pos = UI.with(|c| {
                    let c = c.borrow();
                    let st = c.as_ref()?;
                    let (mx, my) = st
                        .mouse
                        .unwrap_or((st.logical_w as f32 / 2.0, st.logical_h as f32 / 2.0));
                    Some(slint::LogicalPosition::new(mx / st.scale, my / st.scale))
                });
                let win = UI.with(|c| c.borrow().as_ref().and_then(|s| s.window.clone()));
                if let (Some(pos), Some(win)) = (pos, win) {
                    if pressed {
                        win.window().dispatch_event(WindowEvent::PointerPressed {
                            position: pos,
                            button: btn,
                        });
                    } else {
                        win.window().dispatch_event(WindowEvent::PointerReleased {
                            position: pos,
                            button: btn,
                        });
                    }
                    request_redraw();
                }
            }
            input::event::PointerEvent::ScrollWheel(s) => {
                use input::event::pointer::{Axis, PointerScrollEvent};
                let dx = if s.has_axis(Axis::Horizontal) {
                    s.scroll_value_v120(Axis::Horizontal) / 120.0 * 60.0
                } else {
                    0.0
                };
                let dy = if s.has_axis(Axis::Vertical) {
                    s.scroll_value_v120(Axis::Vertical) / 120.0 * 60.0
                } else {
                    0.0
                };
                scroll_at_pointer(-dx, -dy);
            }
            input::event::PointerEvent::ScrollFinger(s) => {
                use input::event::pointer::{Axis, PointerScrollEvent};
                let dx = if s.has_axis(Axis::Horizontal) {
                    s.scroll_value(Axis::Horizontal)
                } else {
                    0.0
                };
                let dy = if s.has_axis(Axis::Vertical) {
                    s.scroll_value(Axis::Vertical)
                } else {
                    0.0
                };
                scroll_at_pointer(-dx, -dy);
            }
            input::event::PointerEvent::ScrollContinuous(s) => {
                use input::event::pointer::{Axis, PointerScrollEvent};
                let dx = if s.has_axis(Axis::Horizontal) {
                    s.scroll_value(Axis::Horizontal)
                } else {
                    0.0
                };
                let dy = if s.has_axis(Axis::Vertical) {
                    s.scroll_value(Axis::Vertical)
                } else {
                    0.0
                };
                scroll_at_pointer(-dx, -dy);
            }
            _ => {}
        },
        input::Event::Touch(te) => {
            use input::event::touch::{TouchEvent, TouchEventPosition, TouchEventSlot};
            match te {
                TouchEvent::Down(d) => {
                    let (pw, ph, rot) = ui_geometry();
                    let x = d.x_transformed(pw);
                    let y = d.y_transformed(ph);
                    let (lx, ly) = physical_to_logical(x, y, rot, pw, ph);
                    let slot = d.slot().unwrap_or(0) as i32;
                    UI.with(|c| {
                        if let Some(st) = c.borrow_mut().as_mut() {
                            touch_set(st, slot, (lx, ly));
                        }
                    });
                    dispatch_touch(slot, lx, ly, i_slint_core::input::TouchPhase::Started);
                }
                TouchEvent::Motion(m) => {
                    let (pw, ph, rot) = ui_geometry();
                    let x = m.x_transformed(pw);
                    let y = m.y_transformed(ph);
                    let (lx, ly) = physical_to_logical(x, y, rot, pw, ph);
                    let slot = m.slot().unwrap_or(0) as i32;
                    UI.with(|c| {
                        if let Some(st) = c.borrow_mut().as_mut() {
                            touch_set(st, slot, (lx, ly));
                        }
                    });
                    dispatch_touch(slot, lx, ly, i_slint_core::input::TouchPhase::Moved);
                }
                TouchEvent::Up(u) => {
                    let slot = u.slot().unwrap_or(0) as i32;
                    let pos = UI.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .map(|st| touch_take(st, slot))
                            .unwrap_or((0.0, 0.0))
                    });
                    dispatch_touch(slot, pos.0, pos.1, i_slint_core::input::TouchPhase::Ended);
                }
                TouchEvent::Cancel(c) => {
                    let slot = c.slot().unwrap_or(0) as i32;
                    let pos = UI.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .map(|st| touch_take(st, slot))
                            .unwrap_or((0.0, 0.0))
                    });
                    dispatch_touch(
                        slot,
                        pos.0,
                        pos.1,
                        i_slint_core::input::TouchPhase::Cancelled,
                    );
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn update_pointer_motion(dx: f64, dy: f64) {
    let win = UI.with(|c| c.borrow().as_ref().and_then(|s| s.window.clone()));
    let Some(win) = win else { return };
    let pos = UI.with(|c| {
        let mut c = c.borrow_mut();
        let st = c.as_mut()?;
        let (rx, ry) = rotate_delta(dx, dy, st.rotation);
        let (mut mx, mut my) = st
            .mouse
            .unwrap_or((st.logical_w as f32 / 2.0, st.logical_h as f32 / 2.0));
        mx = (mx + rx).clamp(0.0, st.logical_w as f32);
        my = (my + ry).clamp(0.0, st.logical_h as f32);
        st.mouse = Some((mx, my));
        Some(slint::LogicalPosition::new(mx / st.scale, my / st.scale))
    });
    if let Some(pos) = pos {
        win.window()
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        request_redraw();
    }
}

fn set_pointer_abs(lx: f32, ly: f32) {
    let win = UI.with(|c| c.borrow().as_ref().and_then(|s| s.window.clone()));
    let Some(win) = win else { return };
    let pos = UI.with(|c| {
        let mut c = c.borrow_mut();
        let st = c.as_mut()?;
        st.mouse = Some((lx, ly));
        Some(slint::LogicalPosition::new(lx / st.scale, ly / st.scale))
    });
    if let Some(pos) = pos {
        win.window()
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        request_redraw();
    }
}

fn scroll_at_pointer(delta_x: f64, delta_y: f64) {
    let (win, pos) = UI.with(|c| {
        let c = c.borrow();
        let Some(st) = c.as_ref() else {
            return (None, None);
        };
        let win = st.window.clone();
        let (mx, my) = st
            .mouse
            .unwrap_or((st.logical_w as f32 / 2.0, st.logical_h as f32 / 2.0));
        (
            win,
            Some(slint::LogicalPosition::new(mx / st.scale, my / st.scale)),
        )
    });
    let (Some(win), Some(pos)) = (win, pos) else { return };
    win.window().dispatch_event(WindowEvent::PointerScrolled {
        position: pos,
        delta_x: delta_x as f32,
        delta_y: delta_y as f32,
    });
    request_redraw();
}

// ---------------------------------------------------------------------------
// IPC（Python 设置页/镜像）
// ---------------------------------------------------------------------------

fn start_ipc(shared: Arc<Shared>, proxy: Proxy) {
    let path = shared.ipc_path.clone();
    let _ = std::fs::remove_file(&path);
    if let Some(parent) = Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let listener = match std::os::unix::net::UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("solune: IPC 绑定 {path} 失败: {e}");
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    let _ = std::thread::Builder::new()
        .name("solune-ipc".into())
        .spawn(move || {
            for conn in listener.incoming() {
                match conn {
                    Ok(stream) => {
                        let shared = shared.clone();
                        let proxy = proxy.clone();
                        std::thread::spawn(move || handle_ipc_conn(stream, shared, proxy));
                    }
                    Err(_) => break,
                }
            }
        });
}

fn handle_ipc_conn(stream: std::os::unix::net::UnixStream, shared: Arc<Shared>, proxy: Proxy) {
    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = std::io::BufReader::new(reader_stream);
    let mut writer = stream;
    use std::io::{BufRead, Write};
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let cmd = line.trim().to_string();
        if cmd.is_empty() {
            continue;
        }
        let reply = execute_ipc(&cmd, &shared, &proxy);
        if writeln!(writer, "{reply}").is_err() {
            break;
        }
        let _ = writer.flush();
    }
}

fn execute_ipc(cmd: &str, shared: &Shared, proxy: &Proxy) -> String {
    let mut parts = cmd.split_whitespace();
    let name = parts.next().unwrap_or("");
    match name {
        "input" => {
            let t = parts.next().unwrap_or("tap").to_string();
            let x: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let y: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let s: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            if !matches!(t.as_str(), "down" | "move" | "up" | "tap" | "wheel") {
                return "err bad input".into();
            }
            if shared.touch_input() {
                return "wake".into();
            }
            let t2 = t;
            let cb: Box<dyn FnOnce() + Send> = Box::new(move || {
                dispatch_input_cmd(&t2, x, y, s);
            });
            if proxy.tx.lock().unwrap().send(cb).is_ok() {
                proxy.wake.wake();
                "ok".into()
            } else {
                "err queue".into()
            }
        }
        "frame" => {
            let mut fs = shared.frame.lock().unwrap();
            let start = fs.seq;
            fs.wanted = true;
            shared.wake.wake();
            let deadline = Instant::now() + Duration::from_millis(1500);
            loop {
                if fs.seq != start {
                    return fs.result.clone();
                }
                let now = Instant::now();
                if now >= deadline {
                    fs.wanted = false;
                    return "err timeout".into();
                }
                let (guard, _) = shared.frame_cv.wait_timeout(fs, deadline - now).unwrap();
                fs = guard;
            }
        }
        "brightness" => {
            let n: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(100);
            let n = n.clamp(1, 100);
            shared.brightness.store(n, Ordering::Relaxed);
            if shared.panel_brightness.is_some() {
                shared.set_panel_brightness(n);
            }
            shared.present_dirty.store(true, Ordering::Relaxed);
            shared.wake.wake();
            "ok".into()
        }
        "screen_off" => {
            shared.screen_off.store(true, Ordering::Relaxed);
            // 面板背光以本命令为准直接断：只看循环里标志位变化的话，
            // 外部（设置页兜底/其它进程）改过 bl_power 后会永久失同步
            shared.set_panel_power(false);
            shared.present_dirty.store(true, Ordering::Relaxed);
            shared.wake.wake();
            "ok".into()
        }
        "screen_on" => {
            shared.screen_off.store(false, Ordering::Relaxed);
            shared.set_panel_power(true);
            shared.present_dirty.store(true, Ordering::Relaxed);
            shared.wake.wake();
            "ok".into()
        }
        "status" => {
            let modes = shared.allowed_modes.lock().unwrap().clone();
            let mode_list = modes
                .iter()
                .map(|m| format!("\"{m}\""))
                .collect::<Vec<_>>()
                .join(",");
            let screens_json = crate::dispsel::screens_json(&shared.screens, &shared.chosen_screen);
            format!(
                "{{\"ok\":true,\"w\":{},\"h\":{},\"frame_w\":{},\"frame_h\":{},\"rotation\":{},\"brightness\":{},\"screen_off\":{},\"resolution\":\"{}\",\"modes\":[{}],\"screen\":{},\"screens\":{}}}",
                shared.phys_w,
                shared.phys_h,
                shared.logical_w,
                shared.logical_h,
                shared.rotation.load(Ordering::Relaxed),
                shared.brightness.load(Ordering::Relaxed),
                shared.screen_off.load(Ordering::Relaxed),
                shared.chosen_resolution,
                mode_list,
                crate::dispsel::json_str(&shared.chosen_screen),
                screens_json
            )
        }
        "quit" => {
            shared.wake.wake();
            let _ = proxy.quit_event_loop();
            "ok".into()
        }
        _ => "err unknown".into(),
    }
}

/// 网页输入坐标 → 逻辑像素坐标并钳到画面内。坐标为负表示在预览图像外松手：
/// 沿用上一次的指针位置（仅 `up` 允许），没有记录时忽略。
fn web_input_pos(
    t: &str,
    x: i32,
    y: i32,
    mouse: Option<(f32, f32)>,
    w: u32,
    h: u32,
) -> Option<(f32, f32)> {
    if x >= 0 && y >= 0 {
        return Some((x.clamp(0, w as i32) as f32, y.clamp(0, h as i32) as f32));
    }
    if t == "up" {
        mouse
    } else {
        None
    }
}

fn dispatch_input_cmd(t: &str, x: i32, y: i32, s: i32) {
    UI.with(|cell| {
        let mut cell = cell.borrow_mut();
        let Some(st) = cell.as_mut() else { return };
        let Some(win) = st.window.clone() else { return };
        let scale = st.scale;
        let Some((px, py)) = web_input_pos(t, x, y, st.mouse, st.logical_w, st.logical_h) else {
            return;
        };
        let pos = slint::LogicalPosition::new(px / scale, py / scale);
        if x >= 0 && y >= 0 {
            st.mouse = Some((px, py));
        }
        let w = win.window();
        match t {
            "down" => {
                w.dispatch_event(WindowEvent::PointerMoved { position: pos });
                w.dispatch_event(WindowEvent::PointerPressed {
                    position: pos,
                    button: PointerEventButton::Left,
                });
            }
            "move" => {
                w.dispatch_event(WindowEvent::PointerMoved { position: pos });
            }
            "up" => {
                w.dispatch_event(WindowEvent::PointerReleased {
                    position: pos,
                    button: PointerEventButton::Left,
                });
            }
            "wheel" => {
                w.dispatch_event(WindowEvent::PointerMoved { position: pos });
                w.dispatch_event(WindowEvent::PointerScrolled {
                    position: pos,
                    delta_x: 0.0,
                    delta_y: -(s as f32) * 60.0,
                });
            }
            _ => {
                w.dispatch_event(WindowEvent::PointerMoved { position: pos });
                w.dispatch_event(WindowEvent::PointerPressed {
                    position: pos,
                    button: PointerEventButton::Left,
                });
                w.dispatch_event(WindowEvent::PointerReleased {
                    position: pos,
                    button: PointerEventButton::Left,
                });
            }
        }
    });
    request_redraw();
}

// ---------------------------------------------------------------------------
// 抓帧
// ---------------------------------------------------------------------------

fn encode_frame(buf: &[Rgb8Pixel], w: u32, h: u32, path: &str) -> bool {
    let n = (w as usize).saturating_mul(h as usize);
    if n == 0 || buf.len() < n {
        return false;
    }
    let mut rgb = Vec::with_capacity(n * 3);
    for p in buf.iter().take(n) {
        rgb.push(p.r);
        rgb.push(p.g);
        rgb.push(p.b);
    }
    let mut out = Vec::new();
    {
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 70);
        if enc
            .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .is_err()
        {
            return false;
        }
    }
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, &out).is_err() {
        return false;
    }
    let _ = std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o644));
    std::fs::rename(&tmp, path).is_ok()
}

// ---------------------------------------------------------------------------
// DRM 初始化
// ---------------------------------------------------------------------------

fn parse_res(s: &str) -> Option<(u16, u16)> {
    let s = s.trim().to_ascii_lowercase();
    let (w, h) = s.split_once('x')?;
    let w: u16 = w.parse().ok()?;
    let h: u16 = h.parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn open_drm(want_res: &str, want_screen: &str) -> Result<DrmCtx, String> {
    let mut candidates = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/dev/dri") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("card") {
                if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                    candidates.push(e.path());
                }
            }
        }
    }
    candidates.sort();
    let mut last_err = String::from("未找到 /dev/dri/card* 显示设备");
    for path in candidates {
        match setup_card(&path, want_res, want_screen) {
            Ok(ctx) => return Ok(ctx),
            Err(e) => last_err = format!("{}: {}", path.display(), e),
        }
    }
    Err(format!(
        "无法初始化 KMS 显示输出（{last_err}）。请确认应用已加入 video/input 组且所接显示屏未被其他显示服务占用"
    ))
}

fn setup_card(path: &Path, want_res: &str, want_screen: &str) -> Result<DrmCtx, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| format!("打开失败: {e}"))?;
    unsafe {
        let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let card = Card(file);
    let handles = card
        .resource_handles()
        .map_err(|e| format!("读取资源失败: {e}"))?;
    let want = parse_res(want_res);

    // 1) 枚举本卡所有 connected 且带模式的输出（供「首选屏幕」下拉 + 选择）
    struct Cand {
        ch: connector::Handle,
        info: crate::dispsel::Screen,
        modes: Vec<drm::control::Mode>,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for &ch in &handles.connectors {
        let conn = match card.get_connector(ch, false) {
            Ok(c) => c,
            Err(_) => continue,
        };
        if conn.state() != connector::State::Connected || conn.modes().is_empty() {
            continue;
        }
        let modes = conn.modes().to_vec();
        let iface = conn.interface().as_str();
        let built_in = crate::dispsel::is_built_in_iface(iface);
        let id = crate::dispsel::screen_id(iface, conn.interface_id());
        let native = modes
            .iter()
            .copied()
            .find(|m| m.mode_type().contains(drm::control::ModeTypeFlags::PREFERRED))
            .or_else(|| modes.first().copied())
            .map(|m| format!("{}x{}", m.size().0, m.size().1))
            .unwrap_or_default();
        let name = crate::dispsel::screen_label(built_in, &id);
        cands.push(Cand {
            ch,
            info: crate::dispsel::Screen {
                id,
                name,
                native,
                built_in,
            },
            modes,
        });
    }
    if cands.is_empty() {
        return Err("没有 connected 且带模式的输出".into());
    }
    let all_screens: Vec<crate::dispsel::Screen> =
        cands.iter().map(|c| c.info.clone()).collect();
    let pairs: Vec<(bool, &str)> = cands
        .iter()
        .map(|c| (c.info.built_in, c.info.id.as_str()))
        .collect();
    let order = crate::dispsel::pick_order(&pairs, want_screen);
    if order.is_empty() {
        return Err(format!("首选屏幕 {want_screen} 未找到或未连接"));
    }

    // 2) 按顺序尝试，直到某个输出的 set_crtc 成功（保留失败回退，且不泄漏已建资源）
    let mut last = String::from("没有可用 CRTC");
    for &i in &order {
        let c = &cands[i];
        let modes = &c.modes;
        let conn = match card.get_connector(c.ch, false) {
            Ok(x) => x,
            Err(_) => continue,
        };
        let mut crtc_h = None;
        if let Some(eh) = conn.current_encoder() {
            if let Ok(enc) = card.get_encoder(eh) {
                crtc_h = enc.crtc();
            }
        }
        if crtc_h.is_none() {
            crtc_h = handles.crtcs.first().copied();
        }
        let Some(crtc_h) = crtc_h else {
            last = "没有可用 CRTC".into();
            continue;
        };
        let crtc_info = match card.get_crtc(crtc_h) {
            Ok(ci) => ci,
            Err(e) => {
                last = format!("读取 CRTC 失败: {e}");
                continue;
            }
        };
        // 「自动」分辨率候选：当前 CRTC 模式 → preferred → 第一个
        let auto_mode = crtc_info
            .mode()
            .filter(|cm| modes.iter().any(|m| m.size() == cm.size()))
            .or_else(|| {
                modes
                    .iter()
                    .copied()
                    .find(|m| m.mode_type().contains(drm::control::ModeTypeFlags::PREFERRED))
            })
            .or_else(|| modes.first().copied());
        let Some(mode) = want
            .and_then(|sz| modes.iter().copied().find(|m| m.size() == sz))
            .or(auto_mode)
        else {
            last = "没有可用显示模式".into();
            continue;
        };
        let auto_res = auto_mode
            .map(|m| format!("{}x{}", m.size().0, m.size().1))
            .unwrap_or_default();
        let (w, h) = (mode.size().0 as u32, mode.size().1 as u32);
        let dumb0 = match card.create_dumb_buffer((w, h), CARD_MODE, 32) {
            Ok(d) => d,
            Err(e) => {
                last = format!("创建 dumb buffer 失败: {e}");
                continue;
            }
        };
        let dumb1 = match card.create_dumb_buffer((w, h), CARD_MODE, 32) {
            Ok(d) => d,
            Err(e) => {
                let _ = card.destroy_dumb_buffer(dumb0);
                last = format!("创建 dumb buffer 失败: {e}");
                continue;
            }
        };
        let fb0 = match card.add_framebuffer(&dumb0, 24, 32) {
            Ok(f) => f,
            Err(e) => {
                let _ = card.destroy_dumb_buffer(dumb0);
                let _ = card.destroy_dumb_buffer(dumb1);
                last = format!("创建 framebuffer 失败: {e}");
                continue;
            }
        };
        let fb1 = match card.add_framebuffer(&dumb1, 24, 32) {
            Ok(f) => f,
            Err(e) => {
                let _ = card.destroy_framebuffer(fb0);
                let _ = card.destroy_dumb_buffer(dumb0);
                let _ = card.destroy_dumb_buffer(dumb1);
                last = format!("创建 framebuffer 失败: {e}");
                continue;
            }
        };
        let orig_fb = crtc_info.framebuffer();
        let orig_mode = crtc_info.mode();
        let orig_pos = crtc_info.position();
        if let Err(e) = card.set_crtc(crtc_h, Some(fb0), (0, 0), &[c.ch], Some(mode)) {
            let _ = card.destroy_framebuffer(fb0);
            let _ = card.destroy_framebuffer(fb1);
            let _ = card.destroy_dumb_buffer(dumb0);
            let _ = card.destroy_dumb_buffer(dumb1);
            last = format!("设置显示模式失败（屏幕可能被其他显示服务占用）: {e}");
            continue;
        }

        let mut mode_names: Vec<String> = Vec::new();
        for m in modes {
            let nm = format!("{}x{}", m.size().0, m.size().1);
            if !mode_names.contains(&nm) {
                mode_names.push(nm);
            }
        }
        return Ok(DrmCtx {
            card,
            crtc: crtc_h,
            connector: c.ch,
            fbs: [fb0, fb1],
            dumb: [Some(dumb0), Some(dumb1)],
            phys_w: w,
            phys_h: h,
            mode,
            orig_fb,
            orig_mode,
            orig_pos,
            front: 0,
            modes: mode_names,
            auto_res,
            screens: all_screens,
            chosen_screen: c.info.id.clone(),
        });
    }
    Err(last)
}

// ---------------------------------------------------------------------------
// 对外接口
// ---------------------------------------------------------------------------

/// 是否 KMS 模式（`SOLUNE_DISPLAY_MODE=kms`，仅 kms feature 构建有效）。
pub fn is_kms_mode() -> bool {
    matches!(std::env::var("SOLUNE_DISPLAY_MODE").as_deref(), Ok("kms"))
}

/// 启动 KMS 平台：打开 DRM、创建 Slint 平台、准备 IPC 与初始显示状态。
pub fn init(
    rotation: u32,
    resolution: &str,
    screen: &str,
    brightness: i32,
    auto_brightness: bool,
    screen_timeout: i64,
) -> Result<(), String> {
    let rotation = normalize_rotation(rotation);
    let want_res = resolution.trim().to_ascii_lowercase();
    let want_screen = screen.trim().to_string();
    let drm = open_drm(&want_res, &want_screen)?;
    let chosen_resolution = format!("{}x{}", drm.phys_w, drm.phys_h);
    let modes: Vec<String> = drm.modes.clone();
    let auto_resolution = drm.auto_res.clone();
    let screens = drm.screens.clone();
    let chosen_screen = drm.chosen_screen.clone();
    let (phys_w, phys_h) = (drm.phys_w, drm.phys_h);
    let (logical_w, logical_h) = if rotation == 90 || rotation == 270 {
        (phys_h, phys_w)
    } else {
        (phys_w, phys_h)
    };
    let scale = ui_scale_for(logical_w, logical_h);
    let wake = Arc::new(WakeFd::new().map_err(|e| format!("创建 eventfd 失败: {e}"))?);
    let (tx, rx) = mpsc::channel();
    let proxy = Proxy {
        tx: Arc::new(Mutex::new(tx)),
        wake: wake.clone(),
        quit: Arc::new(AtomicBool::new(false)),
    };
    let (panel_brightness, panel_bl_power, panel_max) = detect_panel();
    let shared = Arc::new(Shared {
        start: Instant::now(),
        wake: wake.clone(),
        brightness: AtomicI32::new(normalize_brightness(brightness)),
        screen_timeout: AtomicI64::new(screen_timeout.clamp(0, 86400)),
        screen_off: AtomicBool::new(false),
        last_input_ms: AtomicU64::new(0),
        present_dirty: AtomicBool::new(false),
        frame: Mutex::new(FrameState {
            seq: 0,
            wanted: false,
            w: logical_w,
            h: logical_h,
            result: String::new(),
        }),
        frame_cv: Condvar::new(),
        frame_path: env_path("SOLUNE_FRAME_FILE", "/tmp/solune_frame.jpg"),
        ipc_path: env_path("SOLUNE_IPC_SOCK", "/tmp/solune.sock"),
        rotation: AtomicU32::new(rotation),
        allowed_modes: Mutex::new(modes),
        chosen_resolution,
        auto_resolution,
        screens,
        chosen_screen: chosen_screen.clone(),
        requested_screen: want_screen.clone(),
        phys_w,
        phys_h,
        logical_w,
        logical_h,
        scale,
        panel_brightness,
        panel_bl_power,
        panel_max,
    });
    // 启动时应用一次配置亮度：自动亮度开启时交给网页侧的光线传感器线程，
    // 配置 0 表示不接管（保留面板当前亮度）。
    if !auto_brightness && brightness > 0 {
        shared.set_panel_brightness(brightness);
    }
    // 接管显示时确保面板背光是亮的（看板显示进程未运行时可能已经通过设置页关过面板）
    shared.set_panel_power(true);
    // 接管 CRTC 之后立即安装信号处理：启动期收到 SIGTERM/SIGINT 时，事件循环开始后会先恢复显示再退出
    install_signals(&shared);
    let _ = SHARED.set(shared.clone());
    let buf = vec![Rgb8Pixel::new(0, 0, 0); (logical_w as usize) * (logical_h as usize)];
    UI.with(|cell| {
        *cell.borrow_mut() = Some(UiState {
            window: None,
            drm,
            buf,
            logical_w,
            logical_h,
            scale,
            rotation,
            mouse: None,
            touches: Vec::new(),
            first_drawn: false,
        });
    });
    eprintln!(
        "solune: KMS {}x{} screen={} rotation={} logical={}x{} scale={:.3}",
        phys_w, phys_h, chosen_screen, rotation, logical_w, logical_h, scale
    );
    let platform = KmsPlatform {
        shared,
        rx: RefCell::new(Some(rx)),
        proxy,
    };
    slint::platform::set_platform(Box::new(platform))
        .map_err(|e| format!("初始化 Slint KMS 平台失败: {e}"))
}

/// 启动时的界面缩放系数（与主线 `ui_scale_for` 一致）。
pub fn scale() -> f64 {
    SHARED.get().map(|s| s.scale as f64).unwrap_or(1.0)
}

/// 配置热读后调用：亮度/超时即时生效；旋转/分辨率变化返回需要重启并跳到该页。
pub fn apply_config(
    rotation: u32,
    resolution: &str,
    screen: &str,
    brightness: i32,
    auto_brightness: bool,
    screen_timeout: i64,
    page: i32,
) -> Option<i32> {
    let sh = SHARED.get()?;
    let rotation = normalize_rotation(rotation);
    // 自动亮度开启时，亮度由环境光回环经 IPC 写入，配置热读不再用配置值覆盖
    if !auto_brightness {
        let b = normalize_brightness(brightness);
        let old_b = sh.brightness.swap(b, Ordering::Relaxed);
        // 面板可写时每次配置热读都直接写硬件（0 表示不接管，保持现状）：
        // 只按目标值是否变化来判断会漏掉「配置 0 → 100」——两者归一后都是 100，面板却仍停在旧亮度
        if brightness > 0 && sh.panel_brightness.is_some() {
            sh.set_panel_brightness(b);
        }
        if old_b != b {
            sh.present_dirty.store(true, Ordering::Relaxed);
            sh.wake.wake();
        }
    }
    sh.screen_timeout
        .store(screen_timeout.clamp(0, 86400), Ordering::Relaxed);

    let want_res = resolution.trim().to_ascii_lowercase();
    let mode_ok = want_res.is_empty() || {
            let modes = sh.allowed_modes.lock().unwrap();
            modes.iter().any(|m| m == &want_res)
    };
    // 空串表示「自动」：以初始化时记录的自动候选模式为目标，从显式分辨率改回自动时同样重启
    let target_res = if want_res.is_empty() {
        sh.auto_resolution.clone()
    } else {
        want_res
    };
    let changed_rot = rotation != sh.rotation.load(Ordering::Relaxed);
    let changed_res = mode_ok && target_res != sh.chosen_resolution;
    // 首选屏幕变化（含自动↔指定）需重新初始化 KMS，re-exec 后按新屏幕接管
    let changed_screen = screen.trim() != sh.requested_screen;
    if changed_rot || changed_res || changed_screen {
        if RESTART_PAGE.load(Ordering::SeqCst) < 0 {
            RESTART_PAGE.store(page, Ordering::SeqCst);
            let _ = slint::quit_event_loop();
        }
        return Some(page);
    }
    None
}

/// 主循环结束后取出待重启页（`None` 表示正常退出）。
pub fn take_restart_page() -> Option<i32> {
    let p = RESTART_PAGE.swap(-1, Ordering::SeqCst);
    if p >= 0 {
        Some(p)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::web_input_pos;

    #[test]
    fn web_input_pos_release_outside_image_keeps_pointer() {
        // 正常坐标钳到画面内
        assert_eq!(web_input_pos("tap", 10, 999, None, 100, 50), Some((10.0, 50.0)));
        // 图像外松手：沿用上一次的指针位置；没有记录时忽略
        assert_eq!(
            web_input_pos("up", -1, -1, Some((7.0, 8.0)), 100, 50),
            Some((7.0, 8.0))
        );
        assert_eq!(web_input_pos("up", -1, -1, None, 100, 50), None);
        // 按下、移动、滚轮不接受负坐标
        assert_eq!(web_input_pos("down", -1, 5, Some((7.0, 8.0)), 100, 50), None);
        assert_eq!(web_input_pos("wheel", 5, -1, Some((7.0, 8.0)), 100, 50), None);
    }
}
