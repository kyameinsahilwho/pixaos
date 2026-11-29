#!/bin/bash
# focus.sh KEY [KEY...]  -> press each key, then print focused node + its descendants' text
# Used to check D-pad focus order in the PixaOS launcher. Env: ADB, SERIAL (<projector-ip>:5555).
export MSYS_NO_PATHCONV=1
ADB="${ADB:-${LOCALAPPDATA:-}/Android/Sdk/platform-tools/adb.exe}"
[ -n "${SERIAL:-}" ] && ADB_S=("$ADB" -s "$SERIAL") || ADB_S=("$ADB")
F="$(mktemp)"; trap 'rm -f "$F"' EXIT
FW="$(cygpath -m "$F" 2>/dev/null || echo "$F")"   # Windows python needs C:/... paths
for k in "$@"; do
  "${ADB_S[@]}" shell "input keyevent $k"; sleep 1.6
  for t in 1 2 3; do "${ADB_S[@]}" shell 'rm -f /data/local/tmp/f.xml; uiautomator dump /data/local/tmp/f.xml >/dev/null 2>&1'; "${ADB_S[@]}" exec-out cat /data/local/tmp/f.xml > "$F" 2>/dev/null; [ -s "$F" ] && break; sleep 1; done
  python - "$k" "$FW" <<'PY'
import sys,re,xml.etree.ElementTree as ET
try: r=ET.parse(sys.argv[2]).getroot()
except Exception as e: print(sys.argv[1],'-> dump failed',e); sys.exit()
def txt(n):
  t=[n.get('text') or n.get('content-desc') or '']
  for c in n.iter():
    v=c.get('text') or c.get('content-desc')
    if v and v not in t: t.append(v)
  return ' | '.join(x for x in t if x)[:110]
f=[n for n in r.iter('node') if n.get('focused')=='true']
print(f"{sys.argv[1]:<12} -> " + ('NO FOCUS' if not f else f"{f[-1].get('class').split('.')[-1]} {f[-1].get('bounds')} '{txt(f[-1])}'"))
PY
done
