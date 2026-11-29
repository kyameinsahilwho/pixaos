#!/bin/bash
# usage: bench.sh <label>   -- device-side metrics + launcher jank test via D-pad
ADB="$LOCALAPPDATA/Android/Sdk/platform-tools/adb.exe"
L=$1
echo "=== BENCH $L $(date +%T)"
"$ADB" shell 'input keyevent KEYCODE_HOME' ; sleep 3
"$ADB" shell 'dumpsys gfxinfo com.newlink.overseaslauncher reset >/dev/null'
"$ADB" shell 'for i in $(seq 1 12); do input keyevent DPAD_RIGHT; sleep 0.35; done; for i in $(seq 1 12); do input keyevent DPAD_LEFT; sleep 0.35; done; input keyevent DPAD_DOWN; sleep 0.4; for i in 1 2 3 4 5 6; do input keyevent DPAD_RIGHT; sleep 0.35; done; input keyevent DPAD_UP; sleep 0.4'
"$ADB" shell 'dumpsys gfxinfo com.newlink.overseaslauncher | grep -E "Total frames|Janky frames|50th|90th|95th|99th|Slow UI|Slow issue|Slow bitmap" | head -12'
"$ADB" shell 'echo -n "MemFree/Avail: "; grep -E "MemFree|MemAvailable|SwapFree" /proc/meminfo | tr -s " " | tr "\n" " "; echo; echo -n "PSI cpu: "; head -1 /proc/pressure/cpu; echo -n "PSI mem: "; head -1 /proc/pressure/memory; echo -n "gms am_kill in last 4000 events: "; logcat -d -b events -t 4000 | grep am_kill | grep -c gms; echo -n "drop_caches in kernel log: "; logcat -d -b kernel | grep -c drop_caches; echo -n "uptime: "; cat /proc/uptime'
