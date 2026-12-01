package com.pixaos.launcher;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTimestamp;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;

/**
 * One PixaCast v1 ("PXC1") receiver session, implementing pixacast/PROTOCOL.md.
 *
 * Threads (all exist only while a session is alive):
 *  - pxc-net:   preamble + handshake, then reads frames straight into the jitter buffers
 *               (video: one byte ring, audio: fixed slots; no per-frame allocation).
 *  - pxc-ctl:   1 Hz STATS + PING, handshake timeout, REQ_IDR when no KEY, BYE linger.
 *  - pxc-video: MediaCodec (sync API) fed from the AU ring at (due - lead); outputs are
 *               released with a render time taken from the audio master clock; late
 *               frames are decoded but not rendered (section 9.4).
 *  - pxc-audio: AudioTrack (low-latency, blocking writes) = master clock (section 9.3),
 *               gap fill, stale drop after stalls, +-10 ms drift correction (section 9.5).
 * Dead peer (5 s of silence) is the socket read timeout itself, so idle costs nothing.
 */
final class CastSession {
    static final String TAG = "PixaCast";

    static final int PORT = 47800;
    static final int DISCOVERY_PORT = 47801;

    static final int T_HELLO = 0x01, T_HELLO_ACK = 0x02, T_CONFIG = 0x03;
    static final int T_VIDEO = 0x10, T_AUDIO = 0x20;
    static final int T_PING = 0x30, T_PONG = 0x31, T_STATS = 0x32, T_REQ_IDR = 0x33, T_REQ_BITRATE = 0x34;
    static final int T_MEDIA_CONTROL = 0x35;
    static final byte MEDIA_TOGGLE = 1, MEDIA_BACK = 2, MEDIA_FORWARD = 3;
    static final byte MEDIA_BACK_LONG = 4, MEDIA_FORWARD_LONG = 5;
    static final int T_BYE = 0x3F, T_PAD = 0x7F;
    static final int F_KEY = 1, F_DISCONT = 2;

    static final int MAX_VIDEO = 4 * 1024 * 1024;
    static final int MAX_AUDIO = 7680;
    static final int MAX_CTRL = 64 * 1024;

    static final int JITTER_MS = 150;
    static final int MAX_W = 1920, MAX_H = 1080, MAX_FPS = 60;
    static final long NONE = Long.MIN_VALUE;

    private static final byte[] PREAMBLE = {'P', 'X', 'C', '1', 0, 1, 0, 0};
    private static final int RATE = 48000;
    private static final int VIDEO_RING = 4 * 1024 * 1024;
    private static final int AUDIO_SLOTS = 64;

    interface Host {
        /** A valid HELLO was accepted: bring up the cast screen. Any thread. */
        void onHello(CastSession s);

        /** The session is over (socket closed, threads stopped). Any thread. */
        void onEnded(CastSession s);
    }

    private final Socket sock;
    private final Host host;
    private final String rxName, rxId;
    private final Handler ui = new Handler(Looper.getMainLooper());
    final long startUs = nowUs();
    private final long startUptime = SystemClock.uptimeMillis();
    final long jitterUs = JITTER_MS * 1000L;
    private final long avOffsetUs;
    private final long leadFixedUs;

    private DataInputStream in;
    private OutputStream out;
    private final byte[] rh = new byte[16];          // read header (net thread)
    private final byte[] wh = new byte[16];          // write header (under wlock)
    private final byte[] ping = new byte[8];         // ctl thread
    private byte[] ctl = new byte[2048];             // control payloads (net thread)
    private final Object wlock = new Object();
    private final ArrayBlockingQueue<Byte> mediaControls = new ArrayBlockingQueue<>(4);
    private boolean wclosed;                          // under wlock

    volatile boolean running = true;   // media threads
    private volatile boolean ended;
    private volatile boolean closing;
    private volatile long closingAt;
    private volatile boolean fatal;
    volatile String endReason = "";
    volatile String senderName = "Laptop";
    volatile boolean helloOk, configured;
    private volatile boolean senderMediaControl;
    volatile boolean senderLongSeek;

    // CONFIG (written by the net thread only)
    volatile boolean hasVideo, hasAudio;
    volatile String codec = "h264";
    volatile int vw = 1280, vh = 720, fps = 30, kbps;
    private volatile int cfgGen;
    private volatile boolean awaitKey = true;
    private volatile long awaitKeySince = nowUs();
    private volatile boolean flushVideo, flushAudio;

    // Timing (section 9)
    private final Base baseA = new Base(), baseV = new Base();
    /** Audio master clock: A(now) = nowUs + clockOff, NONE until the AudioTrack reports a position. */
    private volatile long clockOff = NONE;

    private volatile VideoQueue vq;
    private volatile AudioQueue aq;

    // Counters: one writer thread each, read by pxc-ctl
    private volatile long rxBytes, padBytes, vrx, dec, ren, late, dropPreKey, dropOverflow, stalls, badKeys;
    private volatile long aDropStale, aGapFill, aUnderrun, aCorrDrop, aCorrIns, aOverflow;
    private volatile long decLatSum, decLatN, decErrors, idrReqs;
    private volatile long shown;          // OnFrameRenderedListener (main thread)
    private volatile long lastVPts = NONE, lastAEnd = NONE, lastVArr = NONE;
    private volatile long vMinOff = Long.MAX_VALUE, aMinOff = Long.MAX_VALUE;
    private volatile long rttUs = NONE;
    private volatile long lastIdrReq = NONE, idrReqAt = NONE;
    private volatile long leadUs = 60_000;
    private volatile String decoderName = "";

    // Shown by the cast screen's stats overlay (written 1 Hz by pxc-ctl).
    volatile String overlay = "waiting for video";
    volatile float statFps;
    volatile float statMbps;
    volatile long statBufMs = NONE;

    /** Posted to the main thread when the session ends / the video config changes. */
    volatile Runnable onEndUi, onConfigUi;

    // Surface hand-off between the UI thread and pxc-video
    private final Object surfLock = new Object();
    private Surface surface;              // under surfLock
    private int surfaceGen;               // under surfLock
    private boolean codecHasSurface;      // under surfLock
    private boolean videoAlive;           // under surfLock

    private Thread netT, ctlT, videoT, audioT;

    CastSession(Socket s, Host host, String rxName, String rxId) {
        this.sock = s;
        this.host = host;
        this.rxName = rxName;
        this.rxId = rxId;
        avOffsetUs = parseLong(AppRepo.sysprop("debug.pixacast.avoffset", "0")) * 1000L;
        leadFixedUs = parseLong(AppRepo.sysprop("debug.pixacast.lead", "0")) * 1000L;
    }

    static long nowUs() {
        return System.nanoTime() / 1000L;
    }

    boolean isEnded() {
        return ended;
    }

    void start() {
        netT = new Thread(this::netLoop, "pxc-net");
        netT.start();
    }

    /** Receiver-side end (BACK, HOME, service stop): BYE, half-close, linger <= 1 s, close. Any thread. */
    void stop(final String reason) {
        if (closing || ended) return;
        closing = true;
        closingAt = SystemClock.uptimeMillis();
        endReason = "receiver: " + reason;
        running = false;
        Thread t = new Thread(() -> {
            bye(reason);
            try {
                sock.setSoTimeout(1000); // the reader discards until EOF or this timeout
            } catch (IOException ignored) {
            }
            Thread c = ctlT;
            if (c != null) c.interrupt();
        }, "pxc-bye");
        t.start();
    }

    // =================================================================== network

    private void netLoop() {
        setPrio(Process.THREAD_PRIORITY_URGENT_DISPLAY);
        String why = "closed";
        boolean silent = false;
        try {
            sock.setTcpNoDelay(true);
            sock.setSoTimeout(5000); // handshake + dead-peer timeout (section 8.1)
            in = new DataInputStream(new BufferedInputStream(sock.getInputStream(), 64 * 1024));
            synchronized (wlock) {
                out = new BufferedOutputStream(sock.getOutputStream(), 8192);
                out.write(PREAMBLE);
                out.flush();
            }
            in.readFully(rh, 0, 8);
            if (rh[0] != 'P' || rh[1] != 'X' || rh[2] != 'C' || rh[3] != '1') {
                silent = true;
                why = "bad magic";
                return;
            }
            int major = ((rh[4] & 0xff) << 8) | (rh[5] & 0xff);
            if (major != 1) {
                bye("version");
                why = "version " + major;
                return;
            }
            ctlT = new Thread(this::ctlLoop, "pxc-ctl");
            ctlT.start();
            why = readLoop();
        } catch (SocketTimeoutException e) {
            if (closing) {
                why = endReason;
            } else {
                bye("timeout");
                why = "timeout (peer silent 5 s)";
            }
        } catch (EOFException e) {
            why = closing ? endReason : "link dropped (EOF without BYE)";
        } catch (IOException e) {
            why = closing ? endReason : "io: " + e.getMessage();
        } catch (Throwable e) {
            Log.e(TAG, "session error", e);
            bye("error: receiver");
            why = "error: " + e;
        } finally {
            if (!silent) Log.i(TAG, "session ends: " + why);
            finish(why);
        }
    }

    /** @return the end reason */
    private String readLoop() throws IOException {
        final DataInputStream in = this.in;
        while (true) {
            in.readFully(rh, 0, 16);
            final int type = rh[0] & 0xff, flags = rh[1] & 0xff;
            final int len = i32(rh, 4);
            final long pts = i64(rh, 8);
            int max = type == T_VIDEO || type == T_PAD ? MAX_VIDEO : (type == T_AUDIO ? MAX_AUDIO : MAX_CTRL);
            if (len < 0 || len > max) {
                bye("error: payload " + (len & 0xffffffffL) + " B over cap");
                return "fatal: oversize payload type 0x" + Integer.toHexString(type);
            }
            if (closing) {
                skip(len);
                continue;
            }
            switch (type) {
                case T_HELLO:
                    onHello(readCtl(len));
                    break;
                case T_CONFIG:
                    onConfig(readCtl(len));
                    break;
                case T_VIDEO:
                    onVideo(flags, pts, len);
                    break;
                case T_AUDIO:
                    onAudio(flags, pts, len);
                    break;
                case T_PING:
                    readRaw(len);
                    send(T_PONG, 0, ctl, 0, len);
                    break;
                case T_PONG:
                    readRaw(len);
                    if (len >= 8) rttUs = nowUs() - i64(ctl, 0);
                    break;
                case T_BYE: {
                    String r = "";
                    try {
                        r = new JSONObject(readCtl(len)).optString("reason", "");
                    } catch (JSONException ignored) {
                    }
                    endReason = "sender BYE '" + r + "'";
                    synchronized (wlock) {
                        wclosed = true;
                    }
                    return endReason;
                }
                case T_PAD:
                    skip(len);
                    padBytes += len;
                    break;
                default: // unknown or wrong-direction types: skip (section 5)
                    skip(len);
                    break;
            }
            if (fatal) return endReason;
        }
    }

    private void onHello(String s) {
        JSONObject j;
        try {
            j = new JSONObject(s);
        } catch (JSONException e) {
            fatalBye("error: bad HELLO");
            return;
        }
        if (helloOk) return;
        senderName = j.optString("name", "Laptop");
        boolean common = false;
        JSONArray v = j.optJSONArray("video");
        if (v != null) {
            for (int i = 0; i < v.length(); i++) {
                String c = v.optString(i);
                if ("h264".equals(c) || "hevc".equals(c)) common = true;
            }
        }
        Log.i(TAG, "HELLO from '" + senderName + "' " + s);
        if (!common) {
            sendJson(T_HELLO_ACK, helloAck(false, "no common video codec", rxName, rxId));
            fatalBye("no common video codec");
            return;
        }
        vq = new VideoQueue(VIDEO_RING);
        aq = new AudioQueue(AUDIO_SLOTS);
        senderMediaControl = j.optBoolean("media_control", false);
        senderLongSeek = senderMediaControl && j.optBoolean("media_control_long_seek", false);
        helloOk = true;
        sendJson(T_HELLO_ACK, helloAck(true, "", rxName, rxId));
        synchronized (surfLock) {
            videoAlive = true;
        }
        videoT = new Thread(this::videoLoop, "pxc-video");
        audioT = new Thread(this::audioLoop, "pxc-audio");
        videoT.start();
        audioT.start();
        host.onHello(this);
    }

    private void onConfig(String s) {
        if (!helloOk) return; // CONFIG MUST follow HELLO_ACK (section 2)
        JSONObject j;
        try {
            j = new JSONObject(s);
        } catch (JSONException e) {
            fatalBye("error: bad CONFIG");
            return;
        }
        Object vo = j.opt("video"), ao = j.opt("audio");
        if (vo instanceof JSONObject) {
            JSONObject v = (JSONObject) vo;
            String c = v.optString("codec", "");
            int w = v.optInt("w", 0), h = v.optInt("h", 0), f = v.optInt("fps", 0);
            if (!("h264".equals(c) || "hevc".equals(c)) || w < 16 || h < 16 || w > MAX_W || h > MAX_H
                    || f < 1 || f > MAX_FPS) {
                fatalBye("unsupported config: " + c + " " + w + "x" + h + "@" + f);
                return;
            }
            boolean changed = !hasVideo || !c.equals(codec) || w != vw || h != vh;
            codec = c;
            vw = w;
            vh = h;
            fps = f;
            kbps = v.optInt("kbps", 0);
            hasVideo = true;
            if (changed) {
                awaitKey = true;
                awaitKeySince = nowUs();
                cfgGen++;
            }
        } else {
            if (hasVideo) cfgGen++;
            hasVideo = false;
        }
        if (ao instanceof JSONObject) {
            JSONObject a = (JSONObject) ao;
            String fmt = a.optString("fmt", "");
            int rate = a.optInt("rate", 0), ch = a.optInt("ch", 0);
            if (!"pcm_s16le".equals(fmt) || rate != RATE || ch != 2) {
                fatalBye("unsupported config: audio " + fmt + " " + rate + " Hz " + ch + " ch");
                return;
            }
            hasAudio = true;
        } else {
            hasAudio = false;
        }
        configured = true;
        Log.i(TAG, "CONFIG " + s);
        Runnable r = onConfigUi;
        if (r != null) ui.post(r);
    }

    private void onVideo(int flags, long pts, int len) throws IOException {
        if (!helloOk || !configured || !hasVideo) {
            skip(len);
            return;
        }
        rxBytes += len;
        vrx++;
        boolean key = (flags & F_KEY) != 0;
        if ((flags & F_DISCONT) != 0) {
            baseV.reset();
            baseA.reset();
            flushVideo = true;
            setAwaitKey();
        }
        if (len == 0) {
            dropPreKey++;
            return;
        }
        if (awaitKey && !key) {
            skip(len);
            dropPreKey++;
            return;
        }
        final VideoQueue q = vq;
        int off = q.reserve(len);
        if (off < 0) {
            skip(len);
            dropOverflow++;
            setAwaitKey();
            requestIdr("video queue full");
            return;
        }
        in.readFully(q.data, off, len);
        final long arr = nowUs();
        if (key) {
            int m = scanAu(q.data, off, len, "hevc".equals(codec), null);
            boolean valid = (m & 8) != 0 && (m & 6) == 6 && (!"hevc".equals(codec) || (m & 1) != 0);
            if (!valid) {
                key = false;
                badKeys++;
            }
        }
        if (awaitKey) {
            if (!key) {
                dropPreKey++;
                return;
            }
            awaitKey = false;
            long at = idrReqAt;
            if (at != NONE) {
                Log.i(TAG, "KEY " + (arr - at) / 1000 + " ms after REQ_IDR");
                idrReqAt = NONE;
            }
        }
        if (!q.commit(off, len, pts, key ? F_KEY : 0, arr)) {
            dropOverflow++;
            setAwaitKey();
            return;
        }
        long la = lastVArr;
        if (la != NONE && arr - la > Math.max(100_000L, 3_000_000L / Math.max(1, fps))) stalls++;
        lastVArr = arr;
        baseV.observe(arr, pts);
        lastVPts = pts;
        long o = arr - pts;
        if (o < vMinOff) vMinOff = o;
    }

    private void onAudio(int flags, long pts, int len) throws IOException {
        if (!helloOk || !configured || !hasAudio || len == 0 || (len & 3) != 0) {
            skip(len);
            return;
        }
        rxBytes += len;
        final AudioQueue q = aq;
        int slot = q.reserve();
        if (slot < 0) {
            skip(len);
            aOverflow++;
            return;
        }
        in.readFully(q.buf[slot], 0, len);
        final long arr = nowUs();
        if ((flags & F_DISCONT) != 0) {
            baseA.reset();
            baseV.reset();
            flushAudio = true;
        }
        q.commit(slot, len, pts, flags);
        baseA.observe(arr, pts);
        lastAEnd = pts + (len >> 2) * 1_000_000L / RATE;
        long o = arr - pts;
        if (o < aMinOff) aMinOff = o;
    }

    private void setAwaitKey() {
        if (!awaitKey) {
            awaitKey = true;
            awaitKeySince = nowUs();
        }
    }

    private String readCtl(int len) throws IOException {
        readRaw(len);
        return new String(ctl, 0, len, StandardCharsets.UTF_8);
    }

    private void readRaw(int len) throws IOException {
        if (ctl.length < len) ctl = new byte[Math.max(len, ctl.length * 2)];
        in.readFully(ctl, 0, len);
    }

    private void skip(int len) throws IOException {
        int left = len;
        while (left > 0) {
            int n = in.skipBytes(left);
            if (n <= 0) {
                if (in.read() < 0) throw new EOFException();
                n = 1;
            }
            left -= n;
        }
    }

    // ------------------------------------------------------------------ sending

    boolean mediaControl(byte action) {
        return running && configured && senderMediaControl && mediaControls.offer(action);
    }

    private boolean send(int type, int flags, byte[] p, int off, int len) {
        synchronized (wlock) {
            if (wclosed || out == null) return false;
            wh[0] = (byte) type;
            wh[1] = (byte) flags;
            wh[2] = 0;
            wh[3] = 0;
            put32(wh, 4, len);
            put64(wh, 8, nowUs());
            try {
                out.write(wh, 0, 16);
                if (len > 0) out.write(p, off, len);
                out.flush();
                return true;
            } catch (IOException e) {
                wclosed = true;
                return false;
            }
        }
    }

    private void sendJson(int type, String json) {
        byte[] b = json.getBytes(StandardCharsets.UTF_8);
        send(type, 0, b, 0, b.length);
    }

    /** BYE + half-close (section 8.5). */
    private void bye(String reason) {
        sendJson(T_BYE, "{\"reason\":" + JSONObject.quote(reason) + "}");
        synchronized (wlock) {
            if (!wclosed) {
                wclosed = true;
                try {
                    sock.shutdownOutput();
                } catch (IOException ignored) {
                }
            }
        }
    }

    private void fatalBye(String reason) {
        endReason = reason;
        bye(reason);
        fatal = true;
    }

    private void requestIdr(String why) {
        long now = nowUs();
        long l = lastIdrReq;
        if (l != NONE && now - l < 1_000_000L) return; // at most once per second (8.3)
        lastIdrReq = now;
        if (idrReqAt == NONE) idrReqAt = now;
        idrReqs++;
        Log.i(TAG, "-> REQ_IDR (" + why + ")");
        send(T_REQ_IDR, 0, null, 0, 0);
    }

    static String helloAck(boolean accept, String reason, String name, String id) {
        try {
            JSONObject j = new JSONObject();
            j.put("accept", accept);
            j.put("reason", reason);
            j.put("name", name);
            j.put("id", id);
            j.put("video", videoCaps());
            j.put("audio", new JSONArray().put("pcm_s16le"));
            j.put("jitter_ms", JITTER_MS);
            j.put("max_kbps", 0);
            j.put("stats_ms", 1000);
            return j.toString();
        } catch (JSONException e) {
            return "{\"accept\":" + accept + "}";
        }
    }

    static JSONArray videoCaps() throws JSONException {
        JSONArray a = new JSONArray();
        for (String c : new String[]{"h264", "hevc"}) {
            a.put(new JSONObject().put("codec", c).put("max_w", MAX_W).put("max_h", MAX_H).put("max_fps", MAX_FPS));
        }
        return a;
    }

    /** Second sender while busy: preamble, HELLO_ACK(accept=false,"busy"), BYE, close (section 1). */
    static void rejectBusy(final Socket s, final String name, final String id) {
        new Thread(() -> {
            try {
                s.setSoTimeout(1000);
                ByteArrayOutputStream b = new ByteArrayOutputStream(512);
                b.write(PREAMBLE);
                frame(b, T_HELLO_ACK, helloAck(false, "busy", name, id));
                frame(b, T_BYE, "{\"reason\":\"busy\"}");
                OutputStream o = s.getOutputStream();
                o.write(b.toByteArray());
                o.flush();
                s.shutdownOutput();
                InputStream i = s.getInputStream();
                byte[] junk = new byte[4096];
                long until = SystemClock.uptimeMillis() + 1000;
                while (SystemClock.uptimeMillis() < until && i.read(junk) >= 0) {
                    // discard until EOF (section 8.5)
                }
            } catch (IOException ignored) {
            } finally {
                try {
                    s.close();
                } catch (IOException ignored) {
                }
            }
            Log.i(TAG, "rejected a second sender (busy)");
        }, "pxc-busy").start();
    }

    private static void frame(ByteArrayOutputStream b, int type, String json) {
        byte[] p = json.getBytes(StandardCharsets.UTF_8);
        byte[] h = new byte[16];
        h[0] = (byte) type;
        put32(h, 4, p.length);
        put64(h, 8, nowUs());
        b.write(h, 0, 16);
        b.write(p, 0, p.length);
    }

    // ================================================================== control

    private void ctlLoop() {
        try {
            ctlRun();
        } catch (Throwable t) {
            Log.e(TAG, "ctl thread", t);
        }
    }

    private void ctlRun() {
        long next = SystemClock.uptimeMillis() + 1000;
        long lastRx = 0, lastRen = 0, lastDecN = 0, lastDecSum = 0, lastShown = 0;
        int secs = 0;
        final StringBuilder sb = new StringBuilder(512);
        while (!ended) {
            long w = Math.max(0, next - SystemClock.uptimeMillis());
            try {
                Byte action = mediaControls.poll(w, TimeUnit.MILLISECONDS);
                if (action != null && running) {
                    send(T_MEDIA_CONTROL, 0, new byte[]{action}, 0, 1);
                }
            } catch (InterruptedException ignored) {
            }
            if (ended) break;
            long up = SystemClock.uptimeMillis();
            if (closing) {
                if (up - closingAt > 1500) closeSocket(); // BYE linger is over (8.5)
                if (up < next) continue;
            }
            if (up < next) continue;
            next += 1000;
            if (next < up) next = up + 1000;
            secs++;
            if (!helloOk) {
                if (up - startUptime > 5000) {
                    endReason = "handshake timeout";
                    bye("handshake timeout");
                    closeSocket();
                    break;
                }
                continue;
            }
            if (!configured || closing) continue;

            final long now = nowUs();
            long rx = rxBytes;
            long rxk = (rx - lastRx) * 8 / 1000;
            lastRx = rx;
            long rn = ren;
            long fpsNow = rn - lastRen;
            lastRen = rn;
            long sh = shown;
            long shownNow = sh - lastShown;
            lastShown = sh;
            long dn = decLatN, ds = decLatSum;
            long decMs = dn > lastDecN ? (ds - lastDecSum) / (dn - lastDecN) / 1000 : -1;
            lastDecN = dn;
            lastDecSum = ds;
            long play = playoutUs(now);
            long vqMs = hasVideo && play != NONE && lastVPts != NONE ? (lastVPts - play) / 1000 : NONE;
            long aqMs = hasAudio && play != NONE && lastAEnd != NONE ? (lastAEnd - play) / 1000 : NONE;
            long vm = vMinOff, am = aMinOff;
            vMinOff = Long.MAX_VALUE;
            aMinOff = Long.MAX_VALUE;
            float avMs = vm != Long.MAX_VALUE && am != Long.MAX_VALUE ? (vm - am) / 1000f : Float.NaN;
            long drops = dropPreKey + dropOverflow + late;

            sb.setLength(0);
            sb.append("{\"t\":").append((now - startUs) / 1000)
                    .append(",\"rx_kbps\":").append(rxk)
                    .append(",\"vrx\":").append(vrx)
                    .append(",\"dec\":").append(dec)
                    .append(",\"ren\":").append(rn)
                    .append(",\"drop\":").append(drops)
                    .append(",\"late\":").append(late)
                    .append(",\"stalls\":").append(stalls);
            if (vqMs != NONE) sb.append(",\"vq_ms\":").append(vqMs);
            if (aqMs != NONE) sb.append(",\"aq_ms\":").append(aqMs);
            long rtt = rttUs;
            if (rtt != NONE) sb.append(",\"rtt_ms\":").append(rtt / 100 / 10f);
            if (!Float.isNaN(avMs)) sb.append(",\"av_ms\":").append(Math.round(avMs * 10) / 10f);
            if (decMs >= 0) sb.append(",\"dec_ms\":").append(decMs);
            long pb = padBytes;
            if (pb > 0) sb.append(",\"pad_kbps\":").append(pb * 8 / 1000);
            padBytes = 0;
            sb.append('}');
            sendJson(T_STATS, sb.toString());
            put64(ping, 0, nowUs());
            send(T_PING, 0, ping, 0, 8);

            if (hasVideo && awaitKey && now - awaitKeySince > 1_000_000L) requestIdr("no valid KEY for 1 s");

            statFps = fpsNow;
            statMbps = rxk / 1000f;
            statBufMs = vqMs != NONE ? vqMs : aqMs;
            String line = String.format(java.util.Locale.ROOT,
                    "%2ds %s %dx%d | ren %d fps (shown %d) | %.2f Mbps | vq %s aq %s ms | late %d drop %d stall %d"
                            + " | dec %s ms lead %d | rtt %s | a: under %d stale %d gap %d corr -%d/+%d | %s",
                    secs, codec, vw, vh, fpsNow, shownNow, rxk / 1000f, fmt(vqMs), fmt(aqMs), late, drops,
                    stalls, decMs < 0 ? "-" : Long.toString(decMs), leadUs / 1000,
                    rtt == NONE ? "-" : (rtt / 100 / 10f) + " ms", aUnderrun, aDropStale, aGapFill, aCorrDrop,
                    aCorrIns, decoderName);
            Log.i(TAG, line);
            overlay = String.format(java.util.Locale.ROOT,
                    "%d fps   %.1f Mbps   buffer %s ms   drops %d\n%s %dx%d@%d   late %d   stalls %d   rtt %s   dec %s ms",
                    fpsNow, rxk / 1000f, fmt(statBufMs), drops, codec.toUpperCase(java.util.Locale.ROOT), vw, vh,
                    fps, late, stalls, rtt == NONE ? "-" : (rtt / 1000) + " ms",
                    decMs < 0 ? "-" : Long.toString(decMs));
        }
    }

    private static String fmt(long v) {
        return v == NONE ? "-" : Long.toString(v);
    }

    private void closeSocket() {
        try {
            sock.close();
        } catch (IOException ignored) {
        }
    }

    private void finish(String why) {
        if (ended) return;
        ended = true;
        running = false;
        if (endReason.isEmpty()) endReason = why;
        closeSocket();
        Thread c = ctlT;
        if (c != null) c.interrupt();
        join(videoT);
        join(audioT);
        if (helloOk) {
            Log.i(TAG, "summary: vrx " + vrx + " dec " + dec + " ren " + ren + " shown " + shown + " late " + late
                    + " preKeyDrop " + dropPreKey + " overflow " + dropOverflow + " badKey " + badKeys
                    + " stalls " + stalls + " decErr " + decErrors + " REQ_IDR " + idrReqs
                    + " | audio underrun " + aUnderrun + " stale " + aDropStale + " gap " + aGapFill
                    + " corr -" + aCorrDrop + "/+" + aCorrIns + " overflow " + aOverflow + " | " + endReason);
        }
        // Let the 4.5 MB of jitter buffers go now (idle launcher PSS budget), off the UI thread.
        vq = null;
        aq = null;
        host.onEnded(this);
        Runnable r = onEndUi;
        if (r != null) ui.post(r);
        Runtime.getRuntime().gc();
    }

    private static void join(Thread t) {
        if (t == null) return;
        try {
            t.join(2000);
        } catch (InterruptedException ignored) {
        }
    }

    /** Playout position (sender-clock us that is being shown/heard now), NONE if unknown. */
    long playoutUs(long now) {
        long off = clockOff;
        if (off != NONE) return now + off;
        long b = hasAudio ? baseA.value : NONE;
        if (b == NONE) b = baseV.value;
        if (b == NONE) return NONE;
        return now - b - jitterUs;
    }

    // ==================================================================== video

    /** Called by the cast screen; null blocks until the decoder has let go of the old surface. */
    void setSurface(Surface s) {
        synchronized (surfLock) {
            surface = s;
            surfaceGen++;
            surfLock.notifyAll();
            if (s == null) {
                long until = SystemClock.uptimeMillis() + 1000;
                while (codecHasSurface && videoAlive) {
                    long w = until - SystemClock.uptimeMillis();
                    if (w <= 0) break;
                    try {
                        surfLock.wait(w);
                    } catch (InterruptedException e) {
                        break;
                    }
                }
            }
        }
    }

    private void videoLoop() {
        setPrio(Process.THREAD_PRIORITY_URGENT_DISPLAY);
        try {
            while (running) {
                try {
                    videoRun();
                } catch (IllegalStateException | IllegalArgumentException e) { // incl. MediaCodec.CodecException
                    Log.w(TAG, "decoder error: " + e);
                    decErrors++;
                    if (running) {
                        setAwaitKey();
                        requestIdr("decoder error");
                        sleepMs(50);
                    }
                }
            }
        } catch (Throwable t) {
            Log.e(TAG, "video thread", t);
        } finally {
            synchronized (surfLock) {
                videoAlive = false;
                codecHasSurface = false;
                surfLock.notifyAll();
            }
        }
    }

    private void videoRun() {
        final MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        final Au a = new Au();
        final long[] feedPts = new long[64];
        final long[] feedAt = new long[64];
        int feedIdx = 0;
        final MediaCodec.OnFrameRenderedListener onShown = (mc, p, n) -> shown++;
        MediaCodec codec = null;
        int codecSurfGen = -1, codecCfgGen = -1;
        boolean needKey = true;
        boolean firstOut = false; // first picture after (re)creating the decoder
        long ema = 30_000;
        try {
            while (running) {
                final VideoQueue q = vq;
                Surface s;
                int sg;
                synchronized (surfLock) {
                    s = surface;
                    sg = surfaceGen;
                }
                if (codec != null && (sg != codecSurfGen || cfgGen != codecCfgGen || !hasVideo)) {
                    codec = releaseCodec(codec);
                    needKey = true;
                }
                if (flushVideo) {
                    flushVideo = false;
                    q.clear();
                    needKey = true;
                    if (codec != null) codec = releaseCodec(codec);
                }
                if (s == null || !hasVideo) {
                    q.trimToLastKey();
                    waitSurface(20);
                    continue;
                }
                long now = nowUs();
                long play = playoutUs(now);
                if (codec == null) {
                    if (!q.peek(a)) {
                        waitSurface(5);
                        continue;
                    }
                    if ((a.flags & F_KEY) == 0) {
                        q.trimToLastKey();
                        if (q.peek(a) && (a.flags & F_KEY) == 0) {
                            q.pop();
                            dropPreKey++;
                            setAwaitKey();
                        }
                        continue;
                    }
                    if (play == NONE) {
                        waitSurface(5);
                        continue;
                    }
                    int cg = cfgGen;
                    synchronized (surfLock) {
                        if (surface != s || surfaceGen != sg) continue;
                        codec = createCodec(s, q.data, a.off, a.len);
                        if (codec != null) codecHasSurface = true;
                    }
                    if (codec == null) {
                        // Unusable stream or decoder: drop this KEY, ask for another one.
                        q.pop();
                        dropPreKey++;
                        setAwaitKey();
                        requestIdr("decoder create failed");
                        sleepMs(200);
                        continue;
                    }
                    codec.setOnFrameRenderedListener(onShown, ui);
                    codecSurfGen = sg;
                    codecCfgGen = cg;
                    needKey = true;
                    firstOut = true;
                }

                // ---- feed: every AU whose due time is within the decode lead
                final long period = 1_000_000L / Math.max(1, fps);
                long waitUs = 4000;
                while (q.peek(a)) {
                    boolean key = (a.flags & F_KEY) != 0;
                    if (needKey && !key) {
                        q.pop();
                        dropPreKey++;
                        continue;
                    }
                    long ahead = play == NONE ? 0 : a.pts - play;
                    if (ahead > leadUs) {
                        waitUs = Math.min(waitUs, ahead - leadUs);
                        break;
                    }
                    int ii = codec.dequeueInputBuffer(0);
                    if (ii < 0) {
                        waitUs = 2000;
                        break;
                    }
                    ByteBuffer bb = codec.getInputBuffer(ii);
                    bb.clear();
                    if (a.len > bb.remaining()) {
                        Log.w(TAG, "AU " + a.len + " B > input buffer " + bb.remaining());
                        codec.queueInputBuffer(ii, 0, 0, a.pts, 0);
                        q.pop();
                        dropOverflow++;
                        needKey = true;
                        setAwaitKey();
                        requestIdr("AU too large");
                        continue;
                    }
                    bb.put(q.data, a.off, a.len);
                    codec.queueInputBuffer(ii, 0, a.len, a.pts, key ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0);
                    feedPts[feedIdx] = a.pts;
                    feedAt[feedIdx] = nowUs();
                    feedIdx = (feedIdx + 1) & 63;
                    q.pop();
                    dec++;
                    needKey = false;
                }

                // ---- drain: render against the master clock
                long timeout = Math.max(500, Math.min(4000, waitUs));
                int oi = codec.dequeueOutputBuffer(info, timeout);
                while (true) {
                    if (oi >= 0) {
                        long t = nowUs();
                        long v = info.presentationTimeUs;
                        for (int k = 0; k < 64; k++) {
                            if (feedPts[k] == v && feedAt[k] != 0) {
                                long lat = t - feedAt[k];
                                feedAt[k] = 0;
                                decLatSum += lat;
                                decLatN++;
                                ema += (lat - ema) / 8;
                                break;
                            }
                        }
                        long pl = playoutUs(t);
                        if (firstOut) {
                            // The hisi decoder's warm-up (activity + codec start + ~100-300 ms
                            // first-output latency) always overruns J, so the KEY picture is
                            // late: show it anyway, so the screen is never black while the
                            // following frames catch up with the audio clock.
                            firstOut = false;
                            codec.releaseOutputBuffer(oi, true);
                            ren++;
                        } else if (pl != NONE && v < pl - period) {
                            codec.releaseOutputBuffer(oi, false); // decoded, not shown (9.4)
                            late++;
                        } else {
                            long due = pl == NONE ? t : t + (v - pl);
                            if (due < t) due = t;
                            if (due > t + 500_000) due = t + 500_000;
                            codec.releaseOutputBuffer(oi, due * 1000L);
                            ren++;
                        }
                        if (leadFixedUs > 0) {
                            leadUs = leadFixedUs;
                        } else {
                            long l = ema + 15_000;
                            leadUs = Math.max(20_000, Math.min(jitterUs, l));
                        }
                    } else if (oi == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        Log.i(TAG, "decoder output format " + codec.getOutputFormat());
                    } else {
                        break;
                    }
                    oi = codec.dequeueOutputBuffer(info, 0);
                }
            }
        } finally {
            releaseCodec(codec);
        }
    }

    private void waitSurface(long ms) {
        synchronized (surfLock) {
            try {
                surfLock.wait(ms);
            } catch (InterruptedException ignored) {
            }
        }
    }

    private MediaCodec releaseCodec(MediaCodec c) {
        if (c != null) {
            try {
                c.stop();
            } catch (RuntimeException ignored) {
            }
            try {
                c.release();
            } catch (RuntimeException ignored) {
            }
        }
        synchronized (surfLock) {
            codecHasSurface = false;
            surfLock.notifyAll();
        }
        return null;
    }

    /** Creates and starts the decoder; csd is split out of the first KEY AU (7.1). Holds surfLock. */
    private MediaCodec createCodec(Surface s, byte[] d, int off, int len) {
        boolean hevc = "hevc".equals(codec);
        String mime = hevc ? MediaFormat.MIMETYPE_VIDEO_HEVC : MediaFormat.MIMETYPE_VIDEO_AVC;
        ByteArrayOutputStream[] csd = {new ByteArrayOutputStream(), new ByteArrayOutputStream()};
        int m = scanAu(d, off, len, hevc, csd);
        if ((m & 6) != 6) {
            Log.w(TAG, "KEY without parameter sets (mask " + m + ")");
            return null;
        }
        MediaCodec c = null;
        for (int attempt = 0; attempt < 2; attempt++) {
            try {
                c = MediaCodec.createDecoderByType(mime);
                MediaFormat f = MediaFormat.createVideoFormat(mime, vw, vh);
                f.setByteBuffer("csd-0", ByteBuffer.wrap(csd[0].toByteArray()));
                if (!hevc) f.setByteBuffer("csd-1", ByteBuffer.wrap(csd[1].toByteArray()));
                boolean ll = false;
                try {
                    ll = c.getCodecInfo().getCapabilitiesForType(mime)
                            .isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency);
                } catch (RuntimeException ignored) {
                }
                if (attempt == 0) {
                    f.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
                    f.setInteger(MediaFormat.KEY_PRIORITY, 0);
                    f.setInteger(MediaFormat.KEY_MAX_WIDTH, MAX_W);
                    f.setInteger(MediaFormat.KEY_MAX_HEIGHT, MAX_H);
                }
                c.configure(f, s, null, 0);
                c.start();
                decoderName = c.getName();
                Log.i(TAG, "decoder " + c.getName() + " " + vw + "x" + vh + " low-latency feature=" + ll
                        + (attempt == 0 ? " (KEY_LOW_LATENCY/PRIORITY/MAX_* set)" : " (plain format)"));
                return c;
            } catch (IOException | RuntimeException e) {
                Log.w(TAG, "decoder configure attempt " + attempt + " failed: " + e);
                if (c != null) {
                    try {
                        c.release();
                    } catch (RuntimeException ignored) {
                    }
                    c = null;
                }
            }
        }
        return null;
    }

    /**
     * Walks the Annex-B NAL units of one AU up to its first slice.
     * @return bit0 VPS, bit1 SPS, bit2 PPS, bit3 first slice is IDR
     */
    static int scanAu(byte[] d, int off, int len, boolean hevc, ByteArrayOutputStream[] csd) {
        final int end = off + len;
        int mask = 0;
        int p = nextStart(d, off, end);
        while (p >= 0 && p < end) {
            int q = nextStart(d, p, end);
            int ne = q < 0 ? end : q - 3;
            while (ne > p && d[ne - 1] == 0) ne--;
            int t = hevc ? (d[p] >> 1) & 0x3f : d[p] & 0x1f;
            int bit = 0;
            if (hevc) {
                if (t == 32) bit = 1;
                else if (t == 33) bit = 2;
                else if (t == 34) bit = 4;
                else if (t == 19 || t == 20) return mask | 8;
                else if (t < 32) return mask;
            } else {
                if (t == 7) bit = 2;
                else if (t == 8) bit = 4;
                else if (t == 5) return mask | 8;
                else if (t >= 1 && t <= 4) return mask;
            }
            if (bit != 0) {
                mask |= bit;
                if (csd != null) {
                    ByteArrayOutputStream o = (!hevc && bit == 4) ? csd[1] : csd[0];
                    o.write(0);
                    o.write(0);
                    o.write(0);
                    o.write(1);
                    o.write(d, p, ne - p);
                }
            }
            p = q;
        }
        return mask;
    }

    private static int nextStart(byte[] d, int i, int end) {
        for (; i + 2 < end; i++) {
            if (d[i + 2] > 1) {
                i += 2;
                continue;
            }
            if (d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1) return i + 3;
        }
        return -1;
    }

    // ==================================================================== audio

    private void audioLoop() {
        setPrio(Process.THREAD_PRIORITY_URGENT_AUDIO);
        final Au a = new Au();
        final byte[] silence = new byte[1920];
        final AudioTimestamp ts = new AudioTimestamp();
        final long[] segFrame = new long[16];
        final long[] segPts = new long[16];
        int seg = -1;
        long written = 0;
        long nextPts = NONE;
        long lastTsNs = 0;
        long winEnd = 0, aqMin = Long.MAX_VALUE, lastCorr = 0, dropBudget = 0;
        boolean dropOne = false, insertOne = false;
        AudioTrack at = null;
        try {
            while (running) {
                final AudioQueue q = aq;
                if (!hasAudio) {
                    if (at != null) at = releaseTrack(at);
                    clockOff = NONE;
                    sleepMs(20);
                    continue;
                }
                if (flushAudio) {
                    flushAudio = false;
                    nextPts = NONE; // resync on the next chunk (DISCONT)
                }
                long now = nowUs();
                if (at == null) {
                    // Start when the first chunk is due: arrival base + J (9.2, 9.3)
                    if (!q.peek(a)) {
                        sleepMs(5);
                        continue;
                    }
                    long b = baseA.value;
                    if (b == NONE) {
                        sleepMs(5);
                        continue;
                    }
                    long due = a.pts + b + jitterUs;
                    if (now < due) {
                        sleepMs(Math.min(10, (due - now) / 1000 + 1));
                        continue;
                    }
                    at = buildTrack();
                    if (at == null) {
                        sleepMs(1000);
                        continue;
                    }
                    // Building the track can take 100+ ms: start on the playout point, not on
                    // a chunk that is already overdue (else the clock starts behind by that much).
                    now = nowUs();
                    long pl0 = now - baseA.value - jitterUs;
                    while (q.peek(a) && a.pts + (a.len >> 2) * 1_000_000L / RATE <= pl0) {
                        q.pop();
                        aDropStale++;
                    }
                    at.play(); // before any blocking write; framePosition counts only our frames
                    written = 0;
                    seg = -1;
                    nextPts = q.peek(a) ? a.pts : pl0;
                    winEnd = now + 500_000;
                    aqMin = Long.MAX_VALUE;
                }

                // Drift / queue control (9.5), on the minimum queue depth of each 500 ms window
                long pl = playoutUs(now);
                long la = lastAEnd;
                if (pl != NONE && la != NONE) aqMin = Math.min(aqMin, la - pl);
                if (now >= winEnd) {
                    if (aqMin != Long.MAX_VALUE && now - lastCorr >= 500_000) {
                        if (aqMin > jitterUs + 100_000) {
                            dropBudget = aqMin - jitterUs; // far behind: catch up at once
                        } else if (aqMin > jitterUs + 40_000) {
                            dropOne = true;
                        } else if (aqMin < jitterUs - 40_000 && q.count() > 0) {
                            insertOne = true;
                        }
                    }
                    aqMin = Long.MAX_VALUE;
                    winEnd = now + 500_000;
                }

                if (!q.peek(a)) {
                    // Underrun / TCP stall: keep the clock running on silence; chunks that
                    // arrive for this time later are dropped as stale (9.6).
                    seg = writePcm(at, silence, 0, 1920, nextPts, written, seg, segFrame, segPts);
                    written += 480;
                    nextPts += 10_000;
                    aUnderrun++;
                    lastTsNs = updateClock(at, ts, lastTsNs, seg, segFrame, segPts);
                    continue;
                }
                long dur = (a.len >> 2) * 1_000_000L / RATE;
                long end = a.pts + dur;
                if (nextPts == NONE || Math.abs(a.pts - nextPts) > 1_000_000L) nextPts = a.pts; // resync
                if (end <= nextPts - 2000) {
                    q.pop();
                    aDropStale++;
                    continue;
                }
                if (a.pts > nextPts + 2000) { // gap: fill with silence, at most 10 ms per pass
                    long g = Math.min(a.pts - nextPts, 10_000);
                    int bytes = (int) (g * RATE / 1_000_000L) * 4;
                    if (bytes <= 0) {
                        nextPts = a.pts;
                        continue;
                    }
                    seg = writePcm(at, silence, 0, bytes, nextPts, written, seg, segFrame, segPts);
                    written += bytes >> 2;
                    nextPts += g;
                    aGapFill++;
                    lastTsNs = updateClock(at, ts, lastTsNs, seg, segFrame, segPts);
                    continue;
                }
                if (dropBudget > 0 || dropOne) {
                    q.pop();
                    nextPts = end;
                    dropBudget -= dur;
                    if (dropOne) aCorrDrop++;
                    dropOne = false;
                    lastCorr = now;
                    continue;
                }
                if (insertOne) {
                    // 10 ms of silence that "precedes" nextPts: the clock steps back, no jump later
                    seg = writePcm(at, silence, 0, 1920, nextPts - 10_000, written, seg, segFrame, segPts);
                    written += 480;
                    insertOne = false;
                    aCorrIns++;
                    lastCorr = now;
                    lastTsNs = updateClock(at, ts, lastTsNs, seg, segFrame, segPts);
                    continue;
                }
                int skipB = 0;
                if (a.pts < nextPts - 2000) { // overlap: trim
                    skipB = (int) ((nextPts - a.pts) * RATE / 1_000_000L) * 4;
                    if (skipB >= a.len) {
                        q.pop();
                        continue;
                    }
                }
                long p = a.pts + (skipB >> 2) * 1_000_000L / RATE;
                seg = writePcm(at, q.buf[a.slot], skipB, a.len - skipB, p, written, seg, segFrame, segPts);
                written += (a.len - skipB) >> 2;
                nextPts = end;
                q.pop();
                lastTsNs = updateClock(at, ts, lastTsNs, seg, segFrame, segPts);
            }
        } catch (Throwable e) {
            Log.w(TAG, "audio error: " + e);
        } finally {
            clockOff = NONE;
            releaseTrack(at);
        }
    }

    /** Writes PCM; starts a new pts segment when this chunk does not continue the previous one. */
    private static int writePcm(AudioTrack at, byte[] b, int off, int len, long pts, long written, int seg,
                                long[] segFrame, long[] segPts) {
        if (seg < 0 || Math.abs(pts - (segPts[seg & 15] + (written - segFrame[seg & 15]) * 1_000_000L / RATE)) > 500) {
            seg++;
            segFrame[seg & 15] = written;
            segPts[seg & 15] = pts;
        }
        int done = 0;
        while (done < len) {
            int n = at.write(b, off + done, len - done, AudioTrack.WRITE_BLOCKING);
            if (n < 0) throw new IllegalStateException("AudioTrack.write " + n);
            if (n == 0) break;
            done += n;
        }
        return seg;
    }

    private long updateClock(AudioTrack at, AudioTimestamp ts, long lastNs, int seg, long[] segFrame, long[] segPts) {
        long nowNs = System.nanoTime();
        if (nowNs - lastNs < 10_000_000L) return lastNs;
        if (at.getTimestamp(ts) && ts.framePosition > 0 && seg >= 0) {
            long fp = ts.framePosition;
            int k = seg;
            int oldest = Math.max(0, seg - 15);
            while (k > oldest && segFrame[k & 15] > fp) k--;
            long p = segPts[k & 15] + (fp - segFrame[k & 15]) * 1_000_000L / RATE;
            clockOff = p - avOffsetUs - ts.nanoTime / 1000L;
        }
        return nowNs;
    }

    private AudioTrack buildTrack() {
        try {
            int min = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
            int size = Math.max(min, 1920 * 4); // >= 40 ms
            AudioTrack t = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                            .build())
                    .setAudioFormat(new AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(RATE)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                            .build())
                    .setBufferSizeInBytes(size)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                    .build();
            Log.i(TAG, "AudioTrack min " + min + " B, buffer " + t.getBufferSizeInFrames() + " frames, perf mode "
                    + t.getPerformanceMode() + ", latency hint " + t.getBufferCapacityInFrames());
            return t;
        } catch (RuntimeException e) {
            Log.w(TAG, "AudioTrack failed: " + e);
            return null;
        }
    }

    private static AudioTrack releaseTrack(AudioTrack t) {
        if (t != null) {
            try {
                t.pause();
                t.flush();
            } catch (RuntimeException ignored) {
            }
            try {
                t.release();
            } catch (RuntimeException ignored) {
            }
        }
        return null;
    }

    // ================================================================== helpers

    private static void setPrio(int p) {
        try {
            Process.setThreadPriority(p);
        } catch (RuntimeException ignored) {
        }
    }

    private static void sleepMs(long ms) {
        try {
            Thread.sleep(Math.max(1, ms));
        } catch (InterruptedException ignored) {
        }
    }

    private static long parseLong(String s) {
        try {
            return Long.parseLong(s.trim());
        } catch (RuntimeException e) {
            return 0;
        }
    }

    static int i32(byte[] b, int o) {
        return ((b[o] & 0xff) << 24) | ((b[o + 1] & 0xff) << 16) | ((b[o + 2] & 0xff) << 8) | (b[o + 3] & 0xff);
    }

    static long i64(byte[] b, int o) {
        return ((long) i32(b, o) << 32) | (i32(b, o + 4) & 0xffffffffL);
    }

    static void put32(byte[] b, int o, int v) {
        b[o] = (byte) (v >>> 24);
        b[o + 1] = (byte) (v >>> 16);
        b[o + 2] = (byte) (v >>> 8);
        b[o + 3] = (byte) v;
    }

    static void put64(byte[] b, int o, long v) {
        put32(b, o, (int) (v >>> 32));
        put32(b, o + 4, (int) v);
    }

    /** base = min(arrival - pts) over a sliding 10 s window, in 1 s buckets (9.1). Net thread writes. */
    static final class Base {
        private final long[] sec = new long[10];
        private final long[] min = new long[10];
        volatile long value = NONE;

        Base() {
            Arrays.fill(sec, NONE);
        }

        void reset() {
            Arrays.fill(sec, NONE);
            value = NONE;
        }

        void observe(long arrUs, long pts) {
            long off = arrUs - pts;
            long s = arrUs / 1_000_000L;
            int i = (int) (s % 10);
            if (sec[i] != s) {
                sec[i] = s;
                min[i] = off;
            } else if (off < min[i]) {
                min[i] = off;
            }
            long m = Long.MAX_VALUE;
            for (int k = 0; k < 10; k++) {
                if (sec[k] != NONE && s - sec[k] < 10 && min[k] < m) m = min[k];
            }
            value = m;
        }
    }

    /** Head-of-queue snapshot (owned by one consumer thread). */
    static final class Au {
        int off, len, flags, slot;
        long pts, arr;
    }

    /**
     * Video jitter buffer: one byte ring plus descriptors. Producer = pxc-net (reserve, read
     * into data outside the lock, commit), consumer = pxc-video (peek, copy out, pop).
     */
    static final class VideoQueue {
        private static final int N = 512;
        final byte[] data;
        private final int cap;
        private final int[] off = new int[N], len = new int[N], flags = new int[N];
        private final long[] pts = new long[N], arr = new long[N];
        private int head, count, wr;

        VideoQueue(int cap) {
            this.cap = cap;
            data = new byte[cap];
        }

        synchronized int reserve(int n) {
            if (count == N || n >= cap) return -1;
            if (count == 0) return 0;
            int rd = off[head];
            if (wr >= rd) {
                if (cap - wr >= n) return wr;
                return n < rd ? 0 : -1;
            }
            return rd - wr > n ? wr : -1;
        }

        synchronized boolean commit(int o, int n, long p, int f, long a) {
            if (count == N) return false;
            int i = (head + count) % N;
            off[i] = o;
            len[i] = n;
            pts[i] = p;
            flags[i] = f;
            arr[i] = a;
            count++;
            wr = o + n;
            return true;
        }

        synchronized boolean peek(Au a) {
            if (count == 0) return false;
            a.off = off[head];
            a.len = len[head];
            a.pts = pts[head];
            a.flags = flags[head];
            a.arr = arr[head];
            return true;
        }

        synchronized void pop() {
            if (count == 0) return;
            head = (head + 1) % N;
            count--;
        }

        synchronized void clear() {
            head = 0;
            count = 0;
            wr = 0;
        }

        /** Consumer only: drops everything before the newest KEY (nothing older is decodable usefully). */
        synchronized void trimToLastKey() {
            int last = -1;
            for (int k = count - 1; k >= 0; k--) {
                if ((flags[(head + k) % N] & F_KEY) != 0) {
                    last = k;
                    break;
                }
            }
            if (last > 0) {
                head = (head + last) % N;
                count -= last;
            }
        }
    }

    /** Audio jitter buffer: fixed 40 ms slots, same producer/consumer contract as VideoQueue. */
    static final class AudioQueue {
        final byte[][] buf;
        private final int n;
        private final int[] len, flags;
        private final long[] pts;
        private int head, count;

        AudioQueue(int n) {
            this.n = n;
            buf = new byte[n][MAX_AUDIO];
            len = new int[n];
            flags = new int[n];
            pts = new long[n];
        }

        synchronized int reserve() {
            return count == n ? -1 : (head + count) % n;
        }

        synchronized void commit(int slot, int l, long p, int f) {
            len[slot] = l;
            pts[slot] = p;
            flags[slot] = f;
            count++;
        }

        synchronized boolean peek(Au a) {
            if (count == 0) return false;
            a.slot = head;
            a.len = len[head];
            a.pts = pts[head];
            a.flags = flags[head];
            return true;
        }

        synchronized void pop() {
            if (count == 0) return;
            head = (head + 1) % n;
            count--;
        }

        synchronized int count() {
            return count;
        }
    }
}
