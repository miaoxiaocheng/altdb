#!/system/bin/sh
ui_print "- altdb: Android 11+ / ARM64"
# Detect the active root provider. The module is installed identically through
# KernelSU, Magisk, and APatch; only the manager version gate differs.
ROOT_KIND=""
if [ "$KSU" = true ]; then
  ROOT_KIND="KernelSU"
elif [ "$APATCH" = true ] || [ -x /data/adb/apd ]; then
  ROOT_KIND="APatch"
elif [ -n "$MAGISK_VER_CODE" ] || [ -d /data/adb/magisk ]; then
  ROOT_KIND="Magisk"
else
  abort "KernelSU, Magisk, or APatch is required"
fi
ui_print "- Root provider: $ROOT_KIND"
[ "$(getprop ro.product.cpu.abi)" = arm64-v8a ] || abort "ARM64 is required"
[ "$(getprop ro.build.version.sdk)" -ge 30 ] || abort "Android 11+ is required"
# KernelSU's privilege barrier depends on manager/UAPI features introduced in
# 3.2.5. Magisk and APatch use SELinux default-deny instead, which is not a
# versioned manager feature, so no version gate applies to them.
if [ "$ROOT_KIND" = "KernelSU" ]; then
  case "$KSU_VER_CODE" in
    ''|*[!0-9]*) abort "Cannot determine KernelSU Manager version" ;;
  esac
  [ "$KSU_VER_CODE" -ge 32525 ] || abort "Update KernelSU Manager to v3.2.5 / 32525 or later"
fi
set_perm "$MODPATH/bin/altdb" 0 0 0755
"$MODPATH/bin/altdb" doctor || abort "Environment/privilege restriction check failed"
set_perm "$MODPATH/post-fs-data.sh" 0 0 0755
set_perm "$MODPATH/watchdog.sh" 0 0 0755
set_perm "$MODPATH/action.sh" 0 0 0755
set_perm "$MODPATH/emulated-soft-reboot.sh" 0 0 0755
set_perm "$MODPATH/hotinstall.sh" 0 0 0755
set_perm "$MODPATH/uninstall.sh" 0 0 0755
# Hot installation is a KernelSU Manager feature that skips a full reboot.
if [ "$KSU_HAS_HOT_INSTALL" = true ]; then
  export MODULE_HOT_INSTALL_REQUEST=true
  export MODULE_HOT_RUN_SCRIPT=hotinstall.sh
  ui_print "- Requesting hot installation; altdb will restart after installation"
fi
ui_print "- Defaults: TCP; random port; adb root disabled"
if [ "$ROOT_KIND" = "KernelSU" ]; then
  ui_print "- Open the module WebUI to pair a computer"
else
  ui_print "- WebUI: http://127.0.0.1:8927 (port may shift; see /data/adb/altdb/webui.log)"
fi
# Each manager assigns the WebUI directory's permissions and context.
