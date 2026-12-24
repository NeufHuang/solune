# 昼夕 · Solune

> 一台面向家人的「常亮家庭中控屏」——`fnOS` 设备 + 触摸屏上的原生看板，低资源、可触摸。

**sol(日) + lune(月)**：昼夜同辉，呼应这台屏随光线与时间变换、全天面朝家人。

## 定位与边界
- 原生渲染（Rust + Slint），软件渲染，常驻内存约 20–30 MB（对比 Chromium 全家桶 ~400 MB）。
- **智能设备统一在 Home Assistant 里添加/管理**；Solune 只从 HA 取数据并下发控制，不写死厂商、不在本项目做设备登录/接入。
- 系统资源监控统一走 **Beszel 协议**（每台主机独立选择，见 `agent/` 与设置页「资源监控主机」）；Glances 支持已于 2026-12-18 移除：
  - **轻量 Agent**（程序名 solagent，默认，`agent/solagent.rs`，Rust 纯 std 单文件）：Beszel 协议 JSON，驻留 PSS **约 0.7MB**、CPU 近 0（明显低于原 Glances）；0.2.0 起支持**逐卡 GPU**（NVIDIA 走 `nvidia-smi`，AMD 走 sysfs，含占用/显存/功耗/温度）；
  - **Beszel 官方 agent**（beszel+ssh 直拉，免 hub，~19MB，带 GPU/SMART 全量采集）。
  - `solagent` 默认只统计物理网卡（无物理网卡时回退全部非 lo 接口）；部分 amdgpu 的 `gpu_busy_percent` 读数失真，可设 `SOLAGENT_NO_GPU=1` 关闭 GPU 采集。

## 功能
- **信息页**：大时钟、天气（温度/体感/风/日出日落、空气质量 AQI/PM2.5、逐小时、未来几天、本周日历条）、**农历/节日/二十四节气**（农历节日如春节/端午/中秋/除夕，公历节日如元旦/劳动节/国庆节）、**倒数日**（多个日期、可选每年循环）、**室内外温湿度对照**、今日日程/待办摘要；时间块下方在有小爱音响播放/暂停状态时显示迷你播放条（上一首 / 播放暂停 / 下一首），无播放状态时隐藏；背景随日出日落做**昼夜主题渐变**。天气地区在设置页「天气」页签选择（配置 `weather_city`/`weather_lat`/`weather_lon`，1–4 秒热生效），地区名显示在天气卡顶部。首页「设备控制」区的开关网格在设置页「页面编排」页签的「首页快捷开关」分块里按 列数 × 行数 配置（1–4 列 × 1–4 行，最多 16 个开关，配置字段 `home_cols`/`home_rows`/`home_switches`）。倒数日配置在 `solune.json` 的 `countdowns` 数组（`name`/`date`/`repeat`）。
- **告警与门铃**：HA 中 `binary_sensor`（水浸/门磁/烟雾/燃气/窗磁等 device_class）触发时信息页顶部弹**红色告警横幅**（点进监控）；`event` 门铃触发自动切到监控页。
- **设备页**：按 HA 实体域自动生成卡片（light/switch/fan/cover/media_player/humidifier/input_boolean 等）；**按房间(area)分组**、支持**常用置顶**；**灯/空调行内滑条**（亮度 0–100%、空调 16–30°C），其余触摸开关。
- **资源页**：多机 CPU/内存/磁盘/负载/温度/电池 + **网速 / GPU / 温度**；CPU/内存/磁盘各自超 90% 时数字变红。
- **生活页**：场景/脚本一键、**一键回家/离家/全关**（本地配置）、媒体播放（**上一/播放/下一/音量−/音量+**）、待办（**可逐项勾选**）、谁在家、HA 通知、日历事件；顶部**倒计时/番茄钟**，**留言板**（只读文件）。
- **监控页**：Tapo 等摄像头抓拍画面（`/api/camera_proxy` 解码显示），**点画面全屏放大**，多摄像头紧凑列表。
- **屏幕体验**：夜间自动调光、空闲 3 分钟 DPMS 息屏、任意触摸唤醒；五页固定侧栏直达，页头统一显示 **HA 连接 / 最近更新时间 / 离线状态**。

## 架构
- UI：`ui/dashboard.slint`（信息/设备/资源/生活/监控 五页 + 固定侧栏 + 告警横幅 + 全屏摄像头）。触控开关、滑条和媒体控制区均加大点击区域；设备、生活、监控和天气无数据时显示对应空态。
- 逻辑：`src/main.rs`
  - 天气：Open-Meteo（当前/逐日/逐小时）+ 空气质量（air-quality-api）。
  - 农历：`src/lunar.rs`（内嵌查表算法，无第三方依赖；节气 + 节日）。
  - HA：`refresh_token` 换 `access_token`，REST 拉 `/api/states`、调 `/api/services/*`、`/api/template`（房间 area）。
  - 资源：按 hosts 行 scheme 分发——`http(s)://` 轻量 Agent solagent（GET / 即回；旧 `beszel+http://` 前缀兼容）；`beszel+ssh://host:port` beszel 官方 agent（ssh 直拉 JSON，密钥 `SOLUNE_BESZEL_KEY`）。解析统一走 Beszel `info.*` 字段（cpu/mp/dp/la/bb/dt/g/bat）；GPU 优先读 `stats.g` 逐卡明细（资源卡底部每卡一行「名称 占用 显存 功耗 温度」，最多 3 行，多余的折叠为「+N 更多」），无逐卡数据时回退 `info.g` 单值，两者都没有则不显示。
  - 资源轮询：资源页可见时每 5 秒刷新，隐藏时降到 30 秒；切回资源页立即刷新。SSH 取数默认用 ControlMaster 复用连接，并为单次探测设置硬超时。
  - 配置热加载：`refresh_token` / hosts 文件 mtime 变化即自动重读，无需重启。
- 运行环境：`Xorg + openbox + unclutter`，systemd 服务 `solune-kiosk`。看板以 1366×768 为逻辑设计基准，启动时按 `xrandr` 当前屏幕分辨率自动设置 `WINIT_X11_SCALE_FACTOR`（如 2548×1365 约 1.777×），分辨率/旋转变化后自动按新尺寸重启；需固定缩放时设 `SOLUNE_SCALE=<倍数>`。
- 多端设置面：`webui/` 独立跨平台设置面（从 fnOS 内嵌页抽取，支持桌面版部署）。

## 构建（必须在目标环境的 Docker 内编译，避免 glibc 版本不兼容）
```bash
# 容器 rust:bookworm；cargo 走 sparse + 镜像源 cargo-config.toml
docker run --rm -v "$PWD":/src -w /src rust:bookworm cargo build --release
# 产物：target/release/solune
```
> 本地直编（非 Docker）时，若 `~/.cargo` 只读或 index 太慢，可把 `CARGO_HOME` 指到工作区内并配镜像源：
> ```bash
> export CARGO_HOME="$PWD/.cargo-home"
> mkdir -p "$CARGO_HOME"
> cat > "$CARGO_HOME/config.toml" <<'EOF'
> [source.crates-io]
> replace-with = "rsproxy-sparse"
> [source.rsproxy-sparse]
> registry = "sparse+https://rsproxy.cn/index/"
> EOF
> cargo build --release
> ```
> 本地 glibc 版本需 ≥ 目标机；正式部署仍以目标机 Docker 编译为准。

## 部署
```bash
install -m755 target/release/solune /opt/kiosk/solune
# /opt/kiosk/xinitrc 末尾：exec /opt/kiosk/solune
systemctl restart solune-kiosk
```

## 运行期配置
- `/opt/kiosk/xinitrc`：X 会话启动脚本（scale=1、DPMS、openbox、unclutter、exec solune）。
- `/opt/kiosk/nightdim.sh` + `kiosk-nightdim.timer`：夜间按点调背光（日间基线记录在 `/opt/kiosk/backlight_day`）。
- `/opt/kiosk/ha_refresh_token`：HA 长期刷新令牌（root 600）。
- `/etc/systemd/system/solune-kiosk.service`：开机全屏自启（Xorg on tty1）。
- 用户配置（均可用环境变量覆盖，见下）：
  - `~/.config/kiosk_hosts`：资源监控主机，每行 `名称|地址`，地址两种写法：
    `http://IP:61210`（轻量 Agent solagent）、`beszel+ssh://IP:45676`（Beszel 官方 agent，需在 fnOS 放私钥 `$VAR/beszel_agent_key`）。
    **fnOS 设置页「资源监控主机」区可直接增删改并选类型、做连通性测试**，保存后按 mtime 热加载，1–5 秒内生效，无需重启。
  - `~/.config/kiosk_favorites`：设备置顶，每行一个 `entity_id`。
  - `~/.config/kiosk_hidden`：设备页隐藏清单，每行一个 `entity_id`（`#` 注释）；另：`unavailable`/`unknown` 的实体默认不进设备页。
  - `~/.config/kiosk_quickacts`：生活页一键按钮，每行 `名称|domain|service|entity`，如 `回家|scene|turn_on|scene.home`。
  - `~/.config/kiosk_notes`：留言板纯文本（屏上只读，手机/ssh 编辑）。
- 环境变量覆盖：`SOLUNE_TOKEN_FILE`、`SOLUNE_HOSTS_FILE`、`SOLUNE_FAVORITES_FILE`、`SOLUNE_HIDDEN_FILE`、`SOLUNE_QUICKACTS_FILE`、`SOLUNE_NOTES_FILE`；调试可用 `SOLUNE_START_PAGE=N` 指定启动页，`SOLUNE_SCALE=<倍数>` 固定界面缩放（不再随屏幕自动缩放）。
- 资源监控各机安装：
  - 轻量 Agent solagent（默认）：`bash agent/install_solagent.sh`（本机）或 `bash agent/install_solagent.sh user@host`（远端；容器编译 rustc 单文件 + systemd `solagent.service`，监听 61210）；
  - Beszel 官方：`beszel-agent -l 45676 -k "$(cat 公钥)"` + systemd，看板侧配 `beszel+ssh://IP:45676` 并放私钥。

## 说明
- 设备/摄像头/媒体/日历等页面内容，取决于 HA 中已接入的实体；实体出现即自动显示。
- 房间分组走 HA `/api/template` 的 `area_name()`（需 HA 2024+），不支持时全部归入「其他」。
- fnOS 应用工程与打包流程在 `fnpack/` 目录维护。

## 许可证

[MIT](LICENSE)
