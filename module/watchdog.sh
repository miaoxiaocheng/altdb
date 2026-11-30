#!/system/bin/sh
MODDIR=${0%/*}

# Detect the root provider. The manager-provided variables are only present
# when the boot script is launched by that manager, so the filesystem is the
# reliable signal: every provider installs its own directory, and Magisk's
# /data/adb/magisk is also present on the other two because they reuse parts
# of its tooling. Test KernelSU and APatch first for that reason.
if [ "$KSU" = true ] || [ -d /data/adb/ksu ]; then
  ROOT_KIND="KernelSU"
elif [ "$APATCH" = true ] || [ -x /data/adb/apd ] || [ -d /data/adb/ap ]; then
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
# Its output goes to a log: a silent exit here is indistinguishable from a
# broken daemon once the page renders, and the page itself can only report
# that the control socket is unreachable.
WEBUI_PID=
start_webui() {
  # Mark the start of each run and name the installed build. webui.log is
  # append-only across updates, so without this two boots are indistinguishable
  # and there is no way to tell which ZIP is actually running.
  VER=$(grep '^version=' "$MODDIR/module.prop" 2>/dev/null | cut -d= -f2)
  CODE=$(grep '^versionCode=' "$MODDIR/module.prop" 2>/dev/null | cut -d= -f2)
  echo "--- $(date) starting WebUI, module $VER ($CODE)" >>"$STATE/webui.log" 2>/dev/null
  # 9>&- so the WebUI does not inherit the watchdog's flock and keep the
  # service lock held after the watchdog exits.
  "$MODDIR/bin/altdb" webui "$MODDIR/webroot" 9>&- </dev/null \
    >>"$STATE/webui.log" 2>&1 &
  WEBUI_PID=$!
  echo "$WEBUI_PID" >"$STATE/webui.pid" 2>/dev/null
}
# Always start the server. KernelSU normally hosts the WebUI in its manager
# WebView, but an extra loopback port costs nothing, while skipping it when
# detection returns nothing leaves the page with no backend at all.
start_webui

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
  # On Magisk and APatch the WebUI is the only way to reach the service, so
  # bring it back if it ever exits instead of leaving the user with a dead page
  # until the next reboot. A provider that was not detected leaves WEBUI_PID
  # empty; start it here rather than staying dead for the whole boot.
  if [ -z "$WEBUI_PID" ] || ! kill -0 "$WEBUI_PID" 2>/dev/null; then
    echo "$(date) webui exited; restarting" >>"$STATE/webui.log" 2>/dev/null
    start_webui
  fi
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
