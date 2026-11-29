#!/usr/bin/env bash
# PixaOS Launcher - Gradle-free build (Git Bash on Windows).
# aapt2 compile -> aapt2 link -> javac --release 11 -> d8 -> add dex -> zipalign -> apksigner
#
# Install (Wi-Fi ADB is the only link; never stream it):
#   adb install -r --no-incremental out/pixaos-launcher.apk
#   adb shell pm grant com.pixaos.launcher android.permission.BLUETOOTH_CONNECT
#   adb shell appops set com.pixaos.launcher SYSTEM_ALERT_WINDOW allow   # PixaCast: lets a cast
#       pop up over other apps (Android 12 background-activity-start exemption); persists
#       across 'install -r', needed again only after an uninstall
#   adb shell am force-stop com.pixaos.launcher && adb shell input keyevent HOME   # cold start
#
# Signing (no password is stored in this script):
#   PIXAOS_KS        keystore path        (default: keystore/pixaos-debug.jks next to this script)
#   PIXAOS_KS_ALIAS  key alias            (default: pixaos)
#   PIXAOS_KS_PASS   store password       (default: read from "$PIXAOS_KS.pass" if that file exists)
#   PIXAOS_KEY_PASS  key password         (default: PIXAOS_KS_PASS)
# If the keystore does not exist, a local debug keystore with a random password is generated and
# the password is written to "<keystore>.pass" (both are gitignored; keep them, or later updates
# of the installed launcher need an uninstall first).
# Output: PIXAOS_APK (default out/pixaos-launcher.apk), PIXAOS_VERSION (default 1.0.0),
#         PIXAOS_VERSION_CODE (default 1).
set -euo pipefail
export MSYS_NO_PATHCONV=1

# Only the API 31 projector is targeted. HomeActivity uses API 29+ calls
# (NetworkCapabilities.getSignalStrength), and javac has no API-level lint here,
# so the minimum is pinned to the real device level everywhere (aapt2, d8, apksigner).
MIN_SDK=31
TARGET_SDK=31

HERE="$(cd "$(dirname "$0")" && pwd -W)"          # Windows-style path (C:/...)
fwd() { printf '%s' "$1" | tr '\\' '/'; }        # C:\x -> C:/x
if [ -n "${ANDROID_SDK_ROOT:-}" ]; then
  SDK="$(fwd "$ANDROID_SDK_ROOT")"
elif [ -n "${LOCALAPPDATA:-}" ]; then
  SDK="$(fwd "$LOCALAPPDATA")/Android/Sdk"
else
  SDK=""
fi
[ -n "$SDK" ] || { echo "Android SDK not found. Set ANDROID_SDK_ROOT to your SDK folder." >&2; exit 1; }
BT="$SDK/build-tools/36.0.0"
ANDROID_JAR="$SDK/platforms/android-35/android.jar"
JDK="$(fwd "${PIXA_JDK:-${JAVA_HOME:-C:/Program Files/Java/jdk-18.0.2.1}}")"
JAVA="$JDK/bin/java.exe"
JAVAC="$JDK/bin/javac.exe"
JARTOOL="$JDK/bin/jar.exe"
KEYTOOL="$JDK/bin/keytool.exe"

OBJ="$HERE/obj"
OUT="$HERE/out"
KS="$(fwd "${PIXAOS_KS:-$HERE/keystore/pixaos-debug.jks}")"
KS_DIR="$(dirname "$KS")"
KS_ALIAS="${PIXAOS_KS_ALIAS:-pixaos}"
APK="$(fwd "${PIXAOS_APK:-$OUT/pixaos-launcher.apk}")"
VERSION_NAME="${PIXAOS_VERSION:-1.0.0}"
VERSION_CODE="${PIXAOS_VERSION_CODE:-1}"

for f in "$BT/aapt2.exe" "$BT/zipalign.exe" "$BT/lib/d8.jar" "$BT/lib/apksigner.jar" "$ANDROID_JAR" \
         "$JAVAC" "$JAVA" "$JARTOOL" "$KEYTOOL"; do
  [ -e "$f" ] || { echo "missing: $f" >&2; exit 1; }
done

# Python (zipfile step). 'python' on Windows is often the Microsoft Store stub, which
# would only fail at the 'package dex' step; probe it now and fall back to 'py -3'.
if [ -n "${PYTHON:-}" ]; then
  PY=("$PYTHON")
else
  PY=(python)
fi
if ! "${PY[@]}" -I -c 'import zipfile' >/dev/null 2>&1; then
  if [ -z "${PYTHON:-}" ] && py -3 -I -c 'import zipfile' >/dev/null 2>&1; then
    PY=(py -3)
  else
    echo "python not usable (tried: ${PY[*]}${PYTHON:-, py -3}); set PYTHON=/path/to/python.exe" >&2
    exit 1
  fi
fi

echo "== clean"
rm -rf "$OBJ"
mkdir -p "$OBJ/gen" "$OBJ/classes" "$OBJ/dex" "$OUT" "$(dirname "$APK")" "$KS_DIR"

echo "== aapt2 compile"
"$BT/aapt2.exe" compile --dir "$HERE/res" -o "$OBJ/res.zip"

echo "== aapt2 link"
"$BT/aapt2.exe" link \
  -o "$OBJ/base.apk" \
  -I "$ANDROID_JAR" \
  --manifest "$HERE/AndroidManifest.xml" \
  --min-sdk-version "$MIN_SDK" \
  --target-sdk-version "$TARGET_SDK" \
  --version-code "$VERSION_CODE" \
  --version-name "$VERSION_NAME" \
  --replace-version \
  --java "$OBJ/gen" \
  "$OBJ/res.zip"

echo "== javac"
SRCS=("$HERE"/src/com/pixaos/launcher/*.java "$OBJ"/gen/com/pixaos/launcher/R.java)
"$JAVAC" --release 11 -nowarn -Xlint:-options -encoding UTF-8 \
  -cp "$ANDROID_JAR" -d "$OBJ/classes" "${SRCS[@]}"

echo "== d8"
"$JARTOOL" cf "$OBJ/classes.jar" -C "$OBJ/classes" .
"$JAVA" -cp "$BT/lib/d8.jar" com.android.tools.r8.D8 \
  --release --min-api "$MIN_SDK" --lib "$ANDROID_JAR" \
  --output "$OBJ/dex" "$OBJ/classes.jar"

echo "== package dex"
"${PY[@]}" -I - "$OBJ/base.apk" "$OBJ/dex/classes.dex" "$OBJ/unaligned.apk" <<'PYEOF'
import shutil, sys, zipfile
base, dex, out = sys.argv[1:4]
shutil.copyfile(base, out)
with zipfile.ZipFile(out, "a", compression=zipfile.ZIP_DEFLATED) as z:
    z.write(dex, "classes.dex")
PYEOF

echo "== zipalign"
"$BT/zipalign.exe" -p -f 4 "$OBJ/unaligned.apk" "$OBJ/aligned.apk"

if [ ! -f "$KS" ]; then
  if [ -f "$APK" ] && [ "${PIXA_NEW_KEY:-0}" != "1" ]; then
    echo "" >&2
    echo "!! keystore missing: $KS" >&2
    echo "!! $APK already exists, so a NEW signing key would be generated." >&2
    echo "!! 'adb install -r' would then fail with INSTALL_FAILED_UPDATE_INCOMPATIBLE and" >&2
    echo "!! force an uninstall of the home app. Restore the keystore, or re-run with" >&2
    echo "!! PIXA_NEW_KEY=1 if a key change is really intended." >&2
    exit 1
  fi
  echo "== keytool (one-time local keystore with a random password)"
  if [ -z "${PIXAOS_KS_PASS:-}" ]; then
    PIXAOS_KS_PASS="$("${PY[@]}" -I -c 'import secrets; print(secrets.token_urlsafe(24))')"
    PIXAOS_KS_PASS="${PIXAOS_KS_PASS%$'\r'}"
    ( umask 077; printf '%s\n' "$PIXAOS_KS_PASS" > "$KS.pass" )
    echo "   password saved to $KS.pass (keep it with the keystore; never commit either)"
  fi
  export PIXAOS_KS_PASS
  "$KEYTOOL" -genkeypair -keystore "$KS" -storetype PKCS12 -alias "$KS_ALIAS" \
    -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass:env PIXAOS_KS_PASS -dname "CN=PixaOS, O=PixaOS"
fi

if [ -z "${PIXAOS_KS_PASS:-}" ]; then
  if [ -f "$KS.pass" ]; then
    PIXAOS_KS_PASS="$(head -n 1 "$KS.pass" | tr -d '\r\n')"
  else
    echo "No password for $KS. Set PIXAOS_KS_PASS, or put it on the first line of $KS.pass." >&2
    exit 1
  fi
fi
# PKCS12 keystores use the store password for the key as well.
PIXAOS_KEY_PASS="${PIXAOS_KEY_PASS:-$PIXAOS_KS_PASS}"
export PIXAOS_KS_PASS PIXAOS_KEY_PASS

echo "== apksigner"
# No v4 signature: an .idsig next to the APK lets newer adb attempt an incremental
# (streamed) install, which a dropped Wi-Fi ADB link can leave half-loaded.
# Passwords reach keytool/apksigner through the environment, never the command line.
rm -f "$APK.idsig"
"$JAVA" -jar "$BT/lib/apksigner.jar" sign \
  --ks "$KS" --ks-key-alias "$KS_ALIAS" --ks-pass env:PIXAOS_KS_PASS --key-pass env:PIXAOS_KEY_PASS \
  --min-sdk-version "$MIN_SDK" \
  --v1-signing-enabled false --v2-signing-enabled true --v3-signing-enabled true \
  --v4-signing-enabled false \
  --out "$APK" "$OBJ/aligned.apk"
"$JAVA" -jar "$BT/lib/apksigner.jar" verify --min-sdk-version "$MIN_SDK" "$APK"

echo "== done: $APK ($(( $(stat -c %s "$APK") / 1024 )) KB)"
echo "   install with: adb install -r --no-incremental \"$APK\""
