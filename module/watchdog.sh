#!/system/bin/sh
MODDIR=${0%/*}

# Detect root provider and start the WebUI server for Magisk/APatch.
if [ "$KSU" = true ]; then
  ROOT_KIND="KernelSU"
elif [ "$APATCH" = true ] || [ -x /data/adb/apd ]; then
  ROOT_KIND="APatch"
elif [ -n "$MAGISK_VER_CODE" ] || [ -d /data/adb/magisk ]; then
  ROOT_KIND="Magisk"
else
  ROOT_KIND=""
fi

# Root managers run boot scripts in their standalone BusyBox shell. Keep the
# lock outside the module directory so an upgrade cannot create a second
# watchdog.
umask 077
STATE=/data/adb/altdb
[ ! -L "$STATE" ] || exit 1
mkdir -p "$STATE" || exit 1
chmod 0700 "$STATE" || exit 1
[ ! -L "$STATE/service.log" ] || exit 1
[ ! -L "$STATE/service.lock" ] || exit 1
[ ! -L "$STATE/webui.pid" ] || exit 1
exec 9>>"$STATE/service.lock" || exit 1
flock -n 9 || exit 0
rm -f "$STATE/service.stop" || exit 1

# Start the WebUI HTTP server for providers without a manager WebView.
# KernelSU hosts the WebUI through its manager; Magisk and APatch use this.
WEBUI_PID=
if [ "$ROOT_KIND" = "Magisk" ] || [ "$ROOT_KIND" = "APatch" ]; then
  "$MODDIR/bin/altdb" webui "$MODDIR/webroot" </dev/null >/dev/null 2>&1 &
  WEBUI_PID=$!
  echo "$WEBUI_PID" >"$STATE/webui.pid" 2>/dev/null
fi

PID=
stopping() {
  [ -n "$PID" ] && kill -TERM "$PID" 2>/dev/null
  [ -n "$PID" ] && wait "$PID" 2>/dev/null
  [ -n "$WEBUI_PID" ] && kill -TERM "$WEBUI_PID" 2>/dev/null
  exit 0
}
trap stopping TERM INT
trap '' HUP
check_stop() {
  if [ -f "$STATE/service.stop" ] || [ -f "$MODDIR/disable" ] || [ -f "$MODDIR/remove" ]; then
    stopping
  fi
}
DELAY=1
while [ ! -f "$MODDIR/disable" ] && [ ! -f "$MODDIR/remove" ]; do
  check_stop
  START=$(date +%s)
  "$MODDIR/bin/altdb" daemon 9>&- >"$STATE/service.log" 2>&1 &
  PID=$!
  while kill -0 "$PID" 2>/dev/null; do
    check_stop
    sleep 1
  done
  wait "$PID"
  RESULT=$?
  PID=
  # The daemon also locks independently to cover manual CLI starts.
  case "$RESULT" in
    0|73) exit 0 ;;
  esac
  NOW=$(date +%s)
  [ $((NOW - START)) -ge 60 ] && DELAY=1
  REMAINING=$DELAY
  while [ "$REMAINING" -gt 0 ]; do
    check_stop
    sleep 1
    REMAINING=$((REMAINING - 1))
  done
  DELAY=$((DELAY * 2))
  [ "$DELAY" -gt 60 ] && DELAY=60
done
