# 昼夕 Solune · fnOS 应用（.fpk，无 VNC）

在 fnOS 里安装后：**设备屏全屏显示昼夕**；同时在 **fnOS 桌面打开一个窗口**（iframe）里也能看到并点按同一块屏。

```
实体屏:  Xorg(:1/vt2) + openbox + solune 全屏
网页端:  同一块 :1 --scrot 逐帧--> MJPEG(:6080) --> <img>；点击/拖动 --> xdotool --> :1
```
单一实例、单块屏；网页只是镜像 + 输入回灌，完全不用 VNC / x11vnc / Xvfb / websockify。

## 依赖（fnOS 基本自带）
- `Xorg` `xinit` `openbox` `xdotool` `scrot` `python3`（这台都已具备）
- `ffmpeg` 的 x11grab 在这台 fnOS 未编译，故抓帧改用 `scrot`（JPG，~30ms/帧）
- 安装时 `cmd/install_init` 对缺失项 `apt-get install`（失败不阻断）

## 运行（run-as: root）
- `cmd/main start`：停掉旧 `solune-kiosk` → `xinit` 起 `X :1 vt2`(Xorg) + openbox + solune；再起 `mjpeg_ui.py`(:6080)
- `cmd/main stop`：杀进程 + `chvt 1` 回到控制台
- 日志：`/var/apps/solune/var/info.log`

## 数据目录（TRIM_PKGVAR = /var/apps/solune/var）
- `ha_refresh_token`：安装时从 `/opt/kiosk/ha_refresh_token` 复制
- `kiosk_hosts` 默认 `fnOS本机|http://127.0.0.1:61208`
- `kiosk_hidden`：设备页隐藏清单（安装时播种）
- 设备页自动隐藏 `unavailable/unknown`

## 入口
- `app/ui/config`：`type=iframe`、`port=6080`、`url=/`
- `mjpeg_ui.py` 绑 `127.0.0.1:6080`，交给 fnOS 网关反代（与 Home Assistant 同款端口入口）

## 构建（关键：glibc 必须 ≤ fnOS 的 2.36）
在较新 glibc 环境编出的二进制在 fnOS 上会 `GLIBC_2.39 not found`。需用 **fnOS 自带 `rust:bookworm` 容器**编译：
```bash
# 在 fnOS 上：把源码 tar 传上去后在容器内 cargo build --release
sudo docker run --rm -v /tmp/solune-build:/src -w /src rust:bookworm bash -c \
  'printf "[source.crates-io]\nreplace-with=\"rs\"\n[source.rs]\nregistry=\"sparse+https://rsproxy.cn/index/\"\n" > /usr/local/cargo/config.toml && cargo build --release'
# 产物 glibc ≤2.35，拷回本地 app/server/solune
```
打包：`bash build.sh`（SOLUNE_BIN 指向 fnOS 兼容二进制）。

## 已知
- 实体屏会话占用 vt2；停止应用会 `chvt 1` 回控制台。
- 应用与旧的 `solune-kiosk.service` 二选一，建议 `systemctl disable --now solune-kiosk` 以免两套 X 并存。
- solune 的 `xdg desktop settings` 警告无害（root 无 session bus）。
