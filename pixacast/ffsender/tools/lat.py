# usage: python lat.py OUTDIR ffmpeg-args...   (ffmpeg must write AUD-delimited h264 to pipe:1)
import sys, subprocess, time, re, os, threading, ctypes
out = sys.argv[1]; os.makedirs(out, exist_ok=True); args = sys.argv[2:]
k32 = ctypes.windll.kernel32
def qpc():
    v = ctypes.c_int64(); k32.QueryPerformanceCounter(ctypes.byref(v)); return v.value
f = ctypes.c_int64(); k32.QueryPerformanceFrequency(ctypes.byref(f)); FREQ = f.value
ps = subprocess.Popen(['powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', sys.argv[0].replace('lat.py', 'flash.ps1'), '-Out', out + '/flash.txt', '-N', '5'])
time.sleep(0.5)
p = subprocess.Popen(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-nostdin'] + args + ['-t', '17', '-f', 'h264', 'pipe:1'], stdout=subprocess.PIPE)
buf = b''; aus = []; es = open(out + '/es.h264', 'wb')
while True:
    d = p.stdout.read1(1 << 20)
    if not d: break
    t = qpc(); es.write(d)
    buf += d
    # count AUD start codes (00 00 00 01 09) completed: an AU completes when the next AUD arrives
    n = len(re.findall(b'\x00\x00\x00\x01\x09', buf))
    while len(aus) < n - 1: aus.append(t)
es.close(); p.wait(); ps.wait()
y = [float(m) for m in re.findall(r'YAVG=([0-9.]+)', subprocess.run(['ffmpeg', '-v', 'error', '-i', out + '/es.h264', '-vf', 'signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-', '-f', 'null', '-'], capture_output=True, text=True).stdout)]
ev = [(l.split()[0], int(l.split()[1])) for l in open(out + '/flash.txt')]
mid = (min(y) + max(y)) / 2
res = []
for k, tq in ev:
    w = k == 'white'
    idx = next((i for i in range(1, min(len(y), len(aus))) if aus[i] >= tq and (y[i] > mid) == w and (y[i-1] > mid) != w), None)
    if idx is not None: res.append((aus[idx] - tq) * 1000 / FREQ)
print(f'{len(aus)} AUs; flip->AU-complete latency ms:', ' '.join(f'{r:.0f}' for r in res))
g = sorted((aus[i] - aus[i-1]) * 1000 / FREQ for i in range(1, len(aus)))
print('inter-AU gap ms p10/p50/p90/max: %.1f %.1f %.1f %.1f, gaps>100ms: %d' % (g[len(g)//10], g[len(g)//2], g[9*len(g)//10], g[-1], sum(1 for x in g if x > 100)))
