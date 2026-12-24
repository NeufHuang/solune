# 昼夕 Solune · fnOS 应用包

在 fnOS 应用中心安装后：**所接显示屏（内置屏或 HDMI/DP 外接屏）直接全屏显示昼夕**（无 Xorg、无 openbox），fnOS 桌面里的应用图标通过**统一网关**打开设置页（`/app/solune/settings`），设置页右侧是实体屏的实时预览，可点按/拖动/滚轮操作。

```
看板进程  Rust + Slint 软件渲染 ──DRM dumb buffer + page flip──> 所接显示屏
          │  Unix Socket（input/frame/brightness/screen_off/status/quit）
网页进程  Python（设置页 + 预览 + HA 令牌接口）──Unix Socket──> fnOS 统一网关 /app/solune
```

## 权限与运行身份

- `config/privilege`：`run-as=package`，专用用户 `solune`，附加组 `video`（访问 `/dev/dri/card*`）与 `input`（访问 `/dev/input/event*`）。
- 不再需要 root；任何场景都不执行 `systemctl` / `chvt` / `pkill Xorg` / `apt-get`。
- 显示屏输出由看板进程自己通过 DRM/KMS 完成（dumb buffer），不写 `/dev/fb0`，也不与 Xorg 抢 VT。
- 灯光传感器自动亮度读取只读 sysfs；调光由看板在输出时按软件亮度系数完成（系统背光 sysfs 无写权限）。

## 目录与数据

| 内容 | 路径 |
| --- | --- |
| 程序 | `$TRIM_APPDEST/server/`（`solune` 看板二进制、`mjpeg_ui.py`、设置页文件） |
| 数据 | `$TRIM_PKGVAR/`（`solune.json`、`kiosk_hosts`、`kiosk_favorites`、`kiosk_hidden`、`ha_refresh_token`、`run/`） |
| 网关 Socket | `$TRIM_APPDEST/app.sock`（0600，由统一网关转发） |
| IPC Socket | `$TRIM_PKGVAR/run/solune.sock`（0600，仅本机同一用户） |
| 日志 | `$TRIM_PKGVAR/info.log` |
| 预览帧 | `$TRIM_PKGVAR/run/frame.jpg`（原子替换） |

- 安装/升级回调负责：准备数据目录并播种默认 `kiosk_hosts` / `kiosk_hidden`。不迁移旧版（1.8.x 及更早）数据：升级请在卸载旧版时一并删除应用数据后再安装。
- 设置页「设备名单」里的 **HA 长期访问令牌**只写不读：`GET /api/token` 只返回是否已配置，`POST /api/token` 原子写入 `ha_refresh_token`（600），不会回显或写日志。保存后立即清空 HA access token 缓存，下一次请求重新换取。
- 卸载默认保留数据目录；需要清空时由用户在应用中心删除应用数据。

## 网关入口与鉴权

- `app/ui/config`：`gatewayPrefix=/app/solune`、`gatewaySocket=app.sock`、`url=/app/solune`、`allUsers=false` + `control.accessPerm=readonly`（官方文档对"仅管理员可见"的标准写法，普通用户不显示入口）。打开桌面入口会 302 到 `/app/solune/settings`（设置页）；镜像页（全屏预览+输入）在 `/app/solune/mirror`。
- `manifest` 不声明 `service_port`，不再监听 TCP 端口（旧版 6080 已移除）。
- 网关转发时携带 `X-Trim-Userid` / `X-Trim-Isadmin` / `X-Trim-Username`。应用侧校验：
  - 所有管理页面与接口（设置页、配置/实体/主机/令牌状态、镜像页、预览帧）在网关模式下都要求 `X-Trim-Userid` 为合法 UID 且 `X-Trim-Isadmin: true`；`app/ui/config` 的 `allUsers=false`，普通 NAS 用户不显示入口。
  - 所有写操作（`POST /api/config`、`/api/hosts`、`/api/token`、`/api/ui/close`、`/api/screen/off`、`/input`）同样要求管理员。
  - 不在网关模式下（旧 X11 部署）：管理接口与网页输入回灌（`/input`）仅本机回环可访问，镜像页/预览帧仍可被局域网浏览器查看。
- 网关 Socket 权限 600、属主为包用户；只有 root 运行的 fnOS 网关与本应用进程可连接，本机其他用户无法伪造身份头。

## 显示与输入

- DRM 输出：枚举全部 connected 且带模式的输出；设置页「首选屏幕」可指定输出到哪块屏（`screen` 配置，连接器名如 `eDP-1`/`HDMI-A-1`），留空为自动——自动时内置屏（eDP/LVDS/DSI/DPI）优先，其余按枚举顺序；指定的屏幕不在当前卡上时自动尝试下一块卡，全部失败才报启动错误。创建两个 dumb buffer 双缓冲 + page flip；启动时选择模式优先级：配置 `resolution` 匹配项 → 当前 CRTC 模式 → preferred → 第一个。
- 旋转 0/90/180/270：界面始终按逻辑方向渲染（90/270 时逻辑宽高与物理宽高互换），输出时旋转并写入物理帧缓冲；触摸/触控笔坐标按相反变换映射回逻辑坐标；鼠标相对位移按旋转轴换算。
- 旋转、分辨率或首选屏幕变化：配置文件热读发现变化后，看板进程 re-exec 自身重新初始化 KMS（保留当前页），不打断网页进程，IPC 短暂断开由 Python 重试/缓存。
- 输入：`libinput`（path 模式，不依赖 udev/libseat）扫描 `/dev/input/event*`，启动后每 5 秒重扫一次，之后接入的鼠标/键盘也能使用；触摸走 Slint 触摸事件，触摸板/鼠标走指针事件；滚轮与网页 `wheel` 命令按 60px/格换算。
- 屏幕：`screen_timeout>0` 时看板在空闲超时后输出黑帧并断开面板背光（写 `bl_power`）；任意触摸/键鼠/网页输入唤醒并恢复背光（唤醒的第一下不传给界面，避免误触）。设置页「关闭屏幕」发送 `screen_off`，「开启屏幕」发送 `screen_on`（`/api/screen/off|on`）；看板显示进程不在时这两个接口直接读写面板 `bl_power`，设置页的屏幕开关按钮仍可用，重新开启界面显示时看板会把面板背光一并打开。
- 亮度：配置 `brightness` 1–100（0 表示不接管、保留面板当前亮度），真正调光写面板 sysfs `brightness`（需要 video 组可写，见下）；面板不可写时退回帧缓冲系数调光。自动亮度线程读取 ALS 后通过 IPC 更新，开启自动亮度时以环境光写入的值为准，配置亮度不再覆盖；JPEG 预览保持原色。
- 退出：`cmd/main stop` 先停网页进程再向后看板进程发 SIGTERM，看板恢复原始 CRTC（控制台回到系统显示）并恢复面板背光后退出。设置页「关闭界面显示」走 `/api/ui/close`：只停看板显示进程（恢复系统显示），网页设置进程保持运行、应用中心状态仍是运行中；设置页随后显示「开启界面显示」（`/api/ui/open`）重新拉起看板，不需要重启应用。

### 面板背光权限（真正调光/关屏/开启屏幕）

看板以 `solune` 用户运行，默认无权写 `/sys/class/backlight/<dev>/{brightness,bl_power}`（root 所有、644）。没有权限时亮度只能靠帧缓冲系数软件调暗（面板硬件亮度不变，关屏也只是黑帧）。

- `cmd/backlight_perms.sh`（root 执行一次）写入 `/etc/udev/rules.d/99-solune-backlight.rules` 与 `/etc/tmpfiles.d/solune-backlight.conf`，把背光节点整成 `root:video 0664`；`solune` 已在 `video` 组，因此可写。
- 安装/升级回调若以 root 运行会自动调用该脚本；以 package 用户运行时跳过，需要管理员手动执行一次：

```bash
sudo bash /var/apps/solune/cmd/backlight_perms.sh
```

- 未执行时应用仍可运行：亮度退回软件调光，「关闭屏幕」只输出黑帧（触摸仍可唤醒）；只是调不了真实背光。

## 相册目录授权

`manifest` 设置 `disable_authorization_path=false`，用户可在 fnOS 应用设置里授权目录。看板检测到 fnOS 环境变量（`TRIM_PKGVAR`/`TRIM_APPDEST`/`TRIM_DATA_ACCESSIBLE_PATHS`/`TRIM_DATA_SHARE_PATHS`）时，相册目录经 `canonicalize` 后必须位于 `TRIM_DATA_ACCESSIBLE_PATHS`、`TRIM_DATA_SHARE_PATHS` 或应用自身目录（`TRIM_PKGVAR`、`TRIM_APPDEST`）之内，按完整目录边界判断并拒绝符号链接逃逸；未授权的目录不会读取。主线桌面构建没有这些变量，行为不变。

## 构建

### 1. 看板二进制（必须 `--features kms`，glibc ≤ 2.36）

在较新 glibc 环境编译的产物无法在 fnOS 运行。使用 fnOS 上的 `rust:bookworm` 容器构建（需要 `libinput-dev`，因为 `libinput` 链接名只有开发包才提供）：

```bash
# 在 fnOS 上（源码目录打包后放到 /tmp/solune-build）
sudo docker run --rm -v /tmp/solune-build:/src -w /src rust:bookworm bash -c '
  apt-get update && apt-get install -y --no-install-recommends libinput-dev libudev-dev libxkbcommon-dev pkg-config libdrm-dev &&
  printf "[source.crates-io]\nreplace-with=\"rs\"\n[source.rs]\nregistry=\"sparse+https://rsproxy.cn/index/\"\n" > /usr/local/cargo/config.toml &&
  cargo build --release --features kms'
# 产物 target/release/solune 需要运行时库：libinput.so.10（fnOS 自带）、glibc 2.36 以内
```

> 主线桌面构建仍是不带 feature 的 `cargo build --release`（winit/X11），不受影响。

### 2. 打包（正式上架必须签名）

```bash
# 私钥不进仓库
openssl req -new -newkey rsa:2048 -nodes -keyout developer.key -out developer.csr \
  -subj "/CN=fnOS Development/O=fnOS/OU=P1"
fnpack cert import -key ./developer.key -crt ./developer.crt
fnpack cert status

SOLUNE_BIN=/path/to/solune ./build.sh   # 默认执行签名构建 fnpack build
# 仅本地测试：SOLUNE_NOSIGN=1 ./build.sh
```

`build.sh` 会把 `../webui/{settings.html,settings.js,solune_settings_core.py}` 拷入 `app/server/`，用 `SOLUNE_BIN` 替换看板二进制，然后 `fnpack build`。未签名包不能提交应用中心。

## 排错

- 启动失败时 `cmd/main` 把原因写入 `TRIM_TEMP_LOGFILE` 并记 `$TRIM_PKGVAR/info.log`；看板显示初始化失败的原因也会写到 `$TRIM_PKGVAR/run/error.txt`，其余运行期错误见 `info.log`。
- 亮度调到 1% 仍很亮/调不动：检查 `/sys/class/backlight/*/brightness` 是否 `root video 0664`，否则执行 `cmd/backlight_perms.sh` 后重启应用；看板启动日志不显示面板状态，可看 `GET /api/config` 的 `display.brightness`（实际面板百分比）与 `status` 的 `brightness`（目标值）。
- 设置页点「关闭界面显示」后「开启界面显示」失败：看 `info.log` 里新看板进程的 `KMS ...`/`无法初始化 KMS 显示输出` 日志，确认所接屏幕未被其他显示服务占用，且 `/var/apps/solune/var/run/solune.pid` 指向新进程。
- 看板日志里 `已接入 N 个输入设备` 表示 libinput 正常；`无法打开输入设备 …` 多为应用未加入 `input` 组或设备权限变化。
- `无法初始化 KMS 显示输出` 多为应用未加入 `video` 组，或目标屏幕正被 Xorg/其他显示服务占用（DRM master 被抢）。
- 网关 403：确认请求来自 fnOS 统一网关（带 `X-Trim-Userid`），写操作需要管理员。
- 网关 502/404：确认 `$TRIM_APPDEST/app.sock` 存在且属主为 `solune`、权限 600；`cmd/main status` 返回 0 表示看板与网页两个进程均在。
