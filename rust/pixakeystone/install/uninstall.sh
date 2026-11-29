#!/usr/bin/env bash
# PixaKeystone uninstaller - HOST side. WRITES TO THE DEVICE: run only with the owner's OK.
#  1. `pixaks off`: stop the daemon, write original.props back exactly, vendor auto-keystone state
#  2. remove the pixaks block from /data/local/nlsu/update_after_boot.sh (atomic, syntax-checked)
#  3. with --purge also delete /data/vendor/pixaks (config, calibration, snapshot, log)
set -euo pipefail
export MSYS_NO_PATHCONV=1
HERE="$(cd "$(dirname "$0")" && (pwd -W 2>/dev/null || pwd))"
ADB="${ADB:-$LOCALAPPDATA/Android/Sdk/platform-tools/adb.exe}"
SERIAL="${SERIAL:-}"
[[ -n "$SERIAL" ]] || { echo "Set SERIAL to the projector's ADB address first, for example SERIAL=<projector-ip>:5555." >&2; exit 1; }
HOOK=/data/local/nlsu/update_after_boot.sh
DIR=/data/vendor/pixaks
PURGE=0; [[ "${1:-}" == "--purge" ]] && PURGE=1
a() { timeout 60 "$ADB" -s "$SERIAL" "$@"; }

timeout 60 "$ADB" connect "$SERIAL" >/dev/null || true
a root || true; sleep 6; timeout 60 "$ADB" connect "$SERIAL" >/dev/null || true; sleep 2
[[ "$(a shell id -u | tr -d '\r')" == "0" ]] || { echo "adb root failed" >&2; exit 1; }

echo "== stop + restore original keystone state"
# off first (it refuses to write while the kill switch exists), then set the kill switch
a shell "if [ -x $DIR/pixaks ]; then $DIR/pixaks off; else echo 'no binary'; fi" || echo "WARNING: pixaks off failed - restore manually from $DIR/original.props"
a shell "[ -d $DIR ] && touch $DIR/disabled; true"

echo "== boot hook"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
a shell "cat $HOOK" | tr -d '\r' > "$TMP/hook.sh"
[[ -s "$TMP/hook.sh" ]] || { echo "could not read $HOOK" >&2; exit 1; }
awk -v remove=1 -f "$HERE/hook_edit.awk" "$TMP/hook.sh" > "$TMP/hook.new"
if cmp -s "$TMP/hook.sh" "$TMP/hook.new"; then
  echo "no pixaks block"
else
  diff -u "$TMP/hook.sh" "$TMP/hook.new" || true
  W="$(cd "$TMP" && (pwd -W 2>/dev/null || pwd))"
  a push "$W/hook.new" "$HOOK.pixaks.new"
  a shell "set -e
/vendor/bin/sh -n $HOOK.pixaks.new
chmod \$(stat -c %a $HOOK) $HOOK.pixaks.new
chown \$(stat -c %u:%g $HOOK) $HOOK.pixaks.new
chcon \$(stat -c %C $HOOK) $HOOK.pixaks.new
mv -f $HOOK.pixaks.new $HOOK
echo block removed; tail -3 $HOOK" || { a shell "rm -f $HOOK.pixaks.new"; echo "hook NOT changed" >&2; exit 1; }
fi

if [[ $PURGE -eq 1 ]]; then
  echo "== purge $DIR"
  a shell "rm -rf $DIR"
else
  echo "(kept $DIR incl. original.props; the 'disabled' kill switch is set. --purge removes it)"
fi
a unroot || true; sleep 6; timeout 60 "$ADB" connect "$SERIAL" >/dev/null || true
echo done
