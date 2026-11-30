#!/system/bin/sh
MODDIR=${0%/*}
# Locate the provider's BusyBox: KernelSU, Magisk, and APatch each ship one.
if [ -x /data/adb/ksu/bin/busybox ]; then
  BUSYBOX=/data/adb/ksu/bin/busybox
elif [ -x /data/adb/magisk/busybox ]; then
  BUSYBOX=/data/adb/magisk/busybox
elif [ -x /data/adb/ap/bin/busybox ]; then
  BUSYBOX=/data/adb/ap/bin/busybox
else
  BUSYBOX=busybox
fi
export ASH_STANDALONE=1
# post-fs-data is blocking: detach the watchdog and all inherited stdio.
"$BUSYBOX" nohup "$BUSYBOX" sh "$MODDIR/watchdog.sh" </dev/null >/dev/null 2>&1 &
