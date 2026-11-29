#!/usr/bin/env bash
# PixaKeystone installer - HOST side (Git Bash on the PC). WRITES TO THE DEVICE: run only with the
# owner's OK. It installs the binary into /data/vendor/pixaks (root 0755; parents not
# world-writable) and puts ONE guarded block into the existing root hook
# /data/local/nlsu/update_after_boot.sh (no .rc edits). It does NOT change any keystone prop and
# does NOT start the daemon; follow README.md "Bring-up" for that.
#
# Usage: SERIAL=<projector-ip>:5555 install/install.sh      (optional env: ADB)
# Build first: bash ../build.sh pixakeystone  and  bash bridge/build.sh (the vendor bridge dex).
set -euo pipefail
export MSYS_NO_PATHCONV=1
HERE="$(cd "$(dirname "$0")" && (pwd -W 2>/dev/null || pwd))"
CRATE="$(cd "$HERE/.." && (pwd -W 2>/dev/null || pwd))"
ADB="${ADB:-$LOCALAPPDATA/Android/Sdk/platform-tools/adb.exe}"
SERIAL="${SERIAL:-}"
[[ -n "$SERIAL" ]] || { echo "Set SERIAL to the projector's ADB address first, for example SERIAL=<projector-ip>:5555." >&2; exit 1; }
BIN="$CRATE/target/armv7-unknown-linux-musleabihf/release/pixaks"
HOOK=/data/local/nlsu/update_after_boot.sh
DIR=/data/vendor/pixaks
a() { timeout 60 "$ADB" -s "$SERIAL" "$@"; }

[[ -f "$BIN" ]] || { echo "build first: bash \"$CRATE/../build.sh\" \"$CRATE\"" >&2; exit 1; }
timeout 60 "$ADB" connect "$SERIAL" >/dev/null || true

echo "== adb root"
a root || true; sleep 6; timeout 60 "$ADB" connect "$SERIAL" >/dev/null || true; sleep 2
[[ "$(a shell id -u | tr -d '\r')" == "0" ]] || { echo "adb root failed" >&2; exit 1; }

echo "== binary"
a shell "mkdir -p $DIR && chown root:root $DIR && chmod 755 $DIR"
# stop a running daemon first; copy next to the target and rename (never cp over a running binary)
a shell "if [ -x $DIR/pixaks ]; then $DIR/pixaks stop || true; fi"
a push "$BIN" "$DIR/pixaks.new"
a shell "chown root:root $DIR/pixaks.new && chmod 755 $DIR/pixaks.new && $DIR/pixaks.new help >/dev/null && mv -f $DIR/pixaks.new $DIR/pixaks && ls -ln $DIR/pixaks && echo installed"

echo "== vendor bridge (ksbridge.dex, used by apply/set to call CusEx.setNativeKeystone)"
DEX="$CRATE/bridge/out/ksbridge.dex"
if [[ -f "$DEX" ]]; then
  a push "$DEX" "$DIR/ksbridge.dex.new"
  a shell "chown root:root $DIR/ksbridge.dex.new && chmod 644 $DIR/ksbridge.dex.new && mv -f $DIR/ksbridge.dex.new $DIR/ksbridge.dex && echo bridge installed"
else
  echo "ksbridge.dex is not built, so pixaks cannot move the picture yet. Run: bash \"$CRATE/bridge/build.sh\", then run this installer again." >&2
fi

echo "== boot hook"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
a shell "cat $HOOK" | tr -d '\r' > "$TMP/hook.sh"
[[ -s "$TMP/hook.sh" ]] || { echo "could not read $HOOK" >&2; exit 1; }
tr -d '\r' < "$HERE/boot_snippet.sh" > "$TMP/snippet.sh"   # core.autocrlf may have added CRs
awk -v snip="$TMP/snippet.sh" -f "$HERE/hook_edit.awk" "$TMP/hook.sh" > "$TMP/hook.new"
if cmp -s "$TMP/hook.sh" "$TMP/hook.new"; then
  echo "hook already contains the current pixaks block"
else
  diff -u "$TMP/hook.sh" "$TMP/hook.new" || true
  W="$(cd "$TMP" && (pwd -W 2>/dev/null || pwd))"
  a push "$W/hook.new" "$HOOK.pixaks.new"
  # syntax check, keep owner/mode/SELinux label of the existing hook, then atomic rename
  a shell "set -e
/vendor/bin/sh -n $HOOK.pixaks.new
[ -e $DIR/update_after_boot.sh.orig ] || cp -p $HOOK $DIR/update_after_boot.sh.orig
chmod \$(stat -c %a $HOOK) $HOOK.pixaks.new
chown \$(stat -c %u:%g $HOOK) $HOOK.pixaks.new
chcon \$(stat -c %C $HOOK) $HOOK.pixaks.new
mv -f $HOOK.pixaks.new $HOOK
echo hook updated: \$(grep -c pixaks $HOOK) pixaks lines" || { a shell "rm -f $HOOK.pixaks.new"; echo "hook NOT changed" >&2; exit 1; }
fi

echo "== adb unroot"
a unroot || true; sleep 6; timeout 60 "$ADB" connect "$SERIAL" >/dev/null || true
cat <<'MSG'
Installed. Nothing keystone-related was changed and the daemon was not started (a running daemon
was stopped for the update).
Next: README.md "Bring-up" (run pixaks as root: adb root; adb shell /data/vendor/pixaks/pixaks status).
From the next boot the hook always starts the daemon; until `pixaks enable` was run and every
calibration step is done it only idles, blocked (no sensor reads, no prop writes).
Kill switch: adb shell touch /data/vendor/pixaks/disabled (as root).
MSG
