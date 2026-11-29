#!/bin/bash
# PixaOS full rollback - restores every value PixaOS changes back to the stock value read from the
# projector before any change (2026-11-29), removes the boot hook, unmounts PixaStream and uninstalls
# the PixaOS launcher. Run from the PC (Git Bash) with the projector reachable over Wi-Fi ADB:
#   SERIAL=<projector-ip>:5555 bash ROLLBACK.sh
# If PixaKeystone is installed, run its uninstaller FIRST (it restores the saved keystone props;
# this script deletes the whole boot hook, pixaks block included):
#   SERIAL=<projector-ip>:5555 bash rust/pixakeystone/install/uninstall.sh --purge
set -u
ADB="${ADB:-${LOCALAPPDATA:-}/Android/Sdk/platform-tools/adb.exe}"
SERIAL="${SERIAL:-}"
[ -n "$SERIAL" ] || { echo "Set SERIAL to the projector's ADB address first, for example: SERIAL=<projector-ip>:5555 bash ROLLBACK.sh" >&2; exit 1; }
"$ADB" connect "$SERIAL" >/dev/null 2>&1
adb_s() { "$ADB" -s "$SERIAL" "$@"; }
adb_s shell '
setprop persist.sys.lr.dropcache_enable true
setprop persist.sys.lr.freeram_high 307200
setprop persist.sys.lr.freeram_normal 153600
setprop persist.sys.lr.freeram_low 102400
setprop persist.sys.lr.efk_launcher_no_bg 102400
setprop persist.sys.lr.efk_launcher_with_bg 102400
setprop persist.sys.lr.kill_launcher_enable true
for p in com.android.cellbroadcastreceiver com.android.dynsystem com.android.printspooler com.android.statementservice com.android.storagemanager com.mobisystems.editor.office_registered com.newlink.service2; do pm enable $p; done
cmd appops set com.zhiying.appstore RUN_ANY_IN_BACKGROUND default
settings put global animator_duration_scale 1.0; settings delete global animator_duration_scale
settings put global window_animation_scale 0.5; settings put global transition_animation_scale 0.5
settings delete global netstats_poll_interval
device_config delete activity_manager_native_boot freeze_debounce_timeout
device_config delete activity_manager freeze_debounce_timeout
cmd location set-location-enabled true
'
# PixaOS launcher -> stock launcher
adb_s shell 'pm enable com.newlink.overseaslauncher'
# root-only parts (boot hook + runtime sysfs); a reboot also resets the runtime values
adb_s root; sleep 6; "$ADB" connect "$SERIAL" >/dev/null; sleep 2
adb_s shell 'rm -f /data/local/nlsu/update_after_boot.sh; echo "com.newlink.overseaslauncher;com.newlink.overseaslauncher.activity.MainActivity" > /data/data/com.newlink.nlprovision/wtp.memory.home; chown system:system /data/data/com.newlink.nlprovision/wtp.memory.home; chmod 0644 /data/data/com.newlink.nlprovision/wtp.memory.home; restorecon /data/data/com.newlink.nlprovision/wtp.memory.home; echo 60 > /proc/sys/vm/swappiness; echo 100 > /proc/sys/vm/vfs_cache_pressure; echo 0-3 > /dev/cpuset/background/cpus'
# PixaStream (Miracast 720p30 patch): stop the app holding the lib, unmount, disable at boot
adb_s shell 'am force-stop com.hisilicon.miracast; umount /system/lib/libhiwfd.so || umount -l /system/lib/libhiwfd.so; touch /data/vendor/pixastream/disabled; md5sum /system/lib/libhiwfd.so'
adb_s unroot; sleep 6; "$ADB" connect "$SERIAL" >/dev/null
adb_s uninstall com.pixaos.launcher
echo "Rollback done - reboot the projector to reload the vendor RAM manager."
