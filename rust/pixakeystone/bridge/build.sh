#!/usr/bin/env bash
# Build the PixaKeystone vendor bridge (src/KsBridge.java -> out/ksbridge.dex) without Gradle.
# KsBridge reaches HitvShare.jar only through reflection, so no vendor jar is needed to compile it.
# On the projector it runs as root:
#   CLASSPATH=/data/vendor/pixaks/ksbridge.dex:/system/framework/HitvShare.jar app_process / KsBridge <cmd>
# Env: ANDROID_SDK_ROOT (default %LOCALAPPDATA%/Android/Sdk), PIXA_JDK or JAVA_HOME.
set -euo pipefail
export MSYS_NO_PATHCONV=1
HERE="$(cd "$(dirname "$0")" && (pwd -W 2>/dev/null || pwd))"
fwd() { printf '%s' "$1" | tr '\\' '/'; }   # C:\x -> C:/x
if [ -n "${ANDROID_SDK_ROOT:-}" ]; then SDK="$(fwd "$ANDROID_SDK_ROOT")"
elif [ -n "${LOCALAPPDATA:-}" ]; then SDK="$(fwd "$LOCALAPPDATA")/Android/Sdk"
else echo "Android SDK not found. Set ANDROID_SDK_ROOT to your SDK folder." >&2; exit 1; fi
BT="${PIXA_BUILD_TOOLS:-$SDK/build-tools/36.0.0}"
ANDROID_JAR="${PIXA_ANDROID_JAR:-$SDK/platforms/android-35/android.jar}"
JDK="$(fwd "${PIXA_JDK:-${JAVA_HOME:-C:/Program Files/Java/jdk-18.0.2.1}}")"
EXE=""; [ -e "$JDK/bin/javac.exe" ] && EXE=".exe"
for f in "$BT/lib/d8.jar" "$ANDROID_JAR" "$JDK/bin/javac$EXE" "$JDK/bin/java$EXE"; do
  [ -e "$f" ] || { echo "Missing $f. Install it, or point ANDROID_SDK_ROOT / PIXA_JDK at the right folder." >&2; exit 1; }
done
rm -rf "$HERE/out"; mkdir -p "$HERE/out/classes"
"$JDK/bin/javac$EXE" --release 11 -nowarn -encoding UTF-8 -cp "$ANDROID_JAR" -d "$HERE/out/classes" "$HERE/src/KsBridge.java"
"$JDK/bin/java$EXE" -cp "$BT/lib/d8.jar" com.android.tools.r8.D8 --release --min-api 31 \
  --lib "$ANDROID_JAR" --output "$HERE/out" "$HERE/out/classes/KsBridge.class"
mv -f "$HERE/out/classes.dex" "$HERE/out/ksbridge.dex"
rm -rf "$HERE/out/classes"
echo "built: $HERE/out/ksbridge.dex ($(stat -c %s "$HERE/out/ksbridge.dex") bytes)"
