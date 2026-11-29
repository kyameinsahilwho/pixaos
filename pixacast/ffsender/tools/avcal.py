import sys, subprocess, re
d = sys.argv[1]
tr = [l.split() for l in open(d + '/trace.txt') if not l.startswith('#')]
hdr = open(d + '/trace.txt').readline().split()
epoch, freq, delay = int(hdr[2]), int(hdr[4]), int(hdr[6])
pts = {int(r[0]): int(r[1]) for r in tr}
arr = {int(r[0]): int(r[2]) for r in tr}
ev = []
for l in open(d + '/flash.txt'):
    k, q = l.split(); ev.append((k, (int(q) - epoch) * 1_000_000 // freq))
out = subprocess.run(['ffmpeg', '-v', 'error', '-i', d + '/sent.es', '-vf', 'signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-', '-f', 'null', '-'], capture_output=True, text=True).stdout
y = [float(m) for m in re.findall(r'YAVG=([0-9.]+)', out)]
lo, hi = min(y), max(y); mid = (lo + hi) / 2
print(f'frames {len(y)} trace {len(pts)} yavg {lo:.1f}..{hi:.1f} video_delay_us {delay}')
for k, t in ev:
    want_white = k == 'white'
    idx = next((i for i in range(len(y)) if i in pts and arr[i] >= t and ((y[i] > mid) == want_white) and (i == 0 or (y[i-1] > mid) != want_white)), None)
    if idx is None:
        print(k, 'not found'); continue
    print(f'{k:5} at {t/1e3:9.1f} ms: first frame #{idx} pts-flip {(pts[idx]-t)/1e3:+7.1f} ms (raw slot-flip {(pts[idx]+delay-t)/1e3:+7.1f}), arrival-flip {(arr[idx]-t)/1e3:+7.1f} ms')
