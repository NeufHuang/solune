#!/bin/bash
# 让 Solune（solune 用户，属 video 组）可以写面板背光 sysfs：
#   /sys/class/backlight/<dev>/brightness  硬件亮度 0..max_brightness
#   /sys/class/backlight/<dev>/bl_power    0 开 / 4 关（真正断开面板背光）
# 需要 root 执行一次；应用以 package 用户运行时无法自行提权。
set -e
if [ "$(id -u)" != 0 ]; then
  echo "backlight_perms: 需要 root 权限（由应用生命周期在 root 下自动调用，或手动 sudo 执行）" >&2
  exit 1
fi

cat > /etc/udev/rules.d/99-solune-backlight.rules <<'EOF'
# Solune: 允许 video 组（solune 用户在其中）写面板背光亮度与电源
ACTION=="add|change", SUBSYSTEM=="backlight", RUN+="/bin/chgrp video /sys/class/backlight/%k/brightness", RUN+="/bin/chmod 664 /sys/class/backlight/%k/brightness", RUN+="/bin/chgrp video /sys/class/backlight/%k/bl_power", RUN+="/bin/chmod 664 /sys/class/backlight/%k/bl_power"
EOF

mkdir -p /etc/tmpfiles.d
cat > /etc/tmpfiles.d/solune-backlight.conf <<'EOF'
# Solune: 开机时保证背光节点对 video 组可写（内核/驱动重建节点后也会由 udev 规则恢复）
z /sys/class/backlight/*/brightness 0664 root video -
z /sys/class/backlight/*/bl_power 0664 root video -
EOF

# 立即生效（新装系统上若无 udevadm 则忽略）
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload >/dev/null 2>&1 || true
  udevadm trigger --subsystem-match=backlight >/dev/null 2>&1 || true
  udevadm settle >/dev/null 2>&1 || true
fi
# 兜底：当前已存在的节点直接改权限
for d in /sys/class/backlight/*; do
  [ -f "$d/brightness" ] || continue
  chgrp video "$d/brightness" 2>/dev/null || true
  chmod 664 "$d/brightness" 2>/dev/null || true
  if [ -f "$d/bl_power" ]; then
    chgrp video "$d/bl_power" 2>/dev/null || true
    chmod 664 "$d/bl_power" 2>/dev/null || true
  fi
done
echo "backlight_perms: ok"
