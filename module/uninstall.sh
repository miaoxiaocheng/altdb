#!/system/bin/sh
MODDIR=${0%/*}
"$MODDIR/bin/altdb" ctl stop >/dev/null 2>&1
# Kill any WebUI server started by the watchdog (Magisk/APatch providers).
pkill -f "altdb webui" 2>/dev/null
# The directory is fixed, module-owned state. Never follow a substituted symlink.
if [ -d /data/adb/altdb ] && [ ! -L /data/adb/altdb ]; then
  rm -rf /data/adb/altdb
fi
