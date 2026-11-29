# >>> pixaks (PixaKeystone) >>>
# Starts the keystone daemon after boot. `daemon --detach` forks, moves the daemon into its own
# cgroups and only then lets this hook continue (pipe handshake), so init's cgroup kill at the end
# of this exec cannot take it along. The daemon waits 45 s itself so the vendor's boot keystone /
# reset3dAuto have run first. It only runs if the directory and the binary are root-owned, not
# symlinks and not group/world-writable (nothing another uid could have planted).
# Kill switch: touch /data/vendor/pixaks/disabled   Remove: run install/uninstall.sh from the PC.
PIXAKS_D=/data/vendor/pixaks
if [ -d $PIXAKS_D ] && [ ! -L $PIXAKS_D ] && [ -O $PIXAKS_D ] && [ -f $PIXAKS_D/pixaks ] && [ ! -L $PIXAKS_D/pixaks ] && [ -O $PIXAKS_D/pixaks ] && [ ! -e $PIXAKS_D/disabled ]; then
  case "$(/vendor/bin/stat -c %a $PIXAKS_D) $(/vendor/bin/stat -c %a $PIXAKS_D/pixaks)" in
    *[0145][0145]\ *[0145][0145]) $PIXAKS_D/pixaks daemon --detach --delay 45 </dev/null >/dev/null 2>&1 ;;
  esac
fi
unset PIXAKS_D
# <<< pixaks (PixaKeystone) <<<
