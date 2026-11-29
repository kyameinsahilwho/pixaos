package com.pixaos.launcher;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.provider.Settings;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.IOException;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketAddress;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;

/**
 * Always-on PixaCast listener, in the launcher's own process.
 *
 * Why a foreground Service here and not plain threads in HomeActivity: PixaOS runs as a
 * STANDARD activity (see the manifest), so while YouTube/Netflix plays the launcher process
 * is an ordinary cached process that LMK kills first, and Android 12 also stops a plain
 * background service about a minute after the app leaves the foreground. A foreground
 * service keeps the process (and port 47800) alive at no CPU cost: two threads sit in
 * blocking accept() / receive() and never wake while idle (no beacon, no polling, no
 * wakelock). Its own footprint is two thread stacks and this class: well under 1 MB.
 *
 * The cast screen is started from the background. On Android 12 that needs an exemption:
 * the appop SYSTEM_ALERT_WINDOW = allow (set once at install, see build.sh); without it a
 * full-screen-intent notification is posted as a fallback.
 */
public final class CastService extends Service implements CastSession.Host {
    static final String TAG = CastSession.TAG;
    private static final String CH_IDLE = "pixacast";
    private static final String CH_LIVE = "pixacast_live";
    private static final int NOTE_IDLE = 1, NOTE_LIVE = 2;

    static volatile CastSession current;
    /** For the PixaCast info screen. */
    static volatile String status = "Starting";
    static volatile boolean listening, discovering;
    private static volatile boolean alive;

    private final Handler main = new Handler(Looper.getMainLooper());
    private volatile ServerSocket server;
    private volatile DatagramSocket disc;
    private String name, id;

    /** Idempotent; called from HomeActivity.onStart (foreground, so the FGS start is allowed). */
    static void ensureRunning(Context c) {
        if (alive) return;
        try {
            c.startForegroundService(new Intent(c, CastService.class));
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot start the cast service: " + e);
        }
    }

    static String deviceName(Context c) {
        String n = null;
        try {
            n = Settings.Global.getString(c.getContentResolver(), Settings.Global.DEVICE_NAME);
        } catch (RuntimeException ignored) {
        }
        // This firmware leaves device_name at the SoC model ("HiDPTAndroid Hi3751V350"):
        // the Bluetooth name ("Zeb-Pixaplay 72 Plus") is what the user knows the box as.
        if (n == null || n.trim().isEmpty() || n.trim().equals(Build.MODEL)) {
            try {
                n = Settings.Secure.getString(c.getContentResolver(), "bluetooth_name");
            } catch (RuntimeException ignored) {
                n = null;
            }
        }
        return n == null || n.trim().isEmpty() ? "PixaPlay" : n.trim();
    }

    @Override
    public void onCreate() {
        super.onCreate();
        alive = true;
        startForeground(NOTE_IDLE, idleNote());
        name = deviceName(this);
        id = receiverId();
        Thread a = new Thread(this::acceptLoop, "pxc-accept");
        a.setDaemon(true);
        a.start();
        Thread d = new Thread(this::discoveryLoop, "pxc-disc");
        d.setDaemon(true);
        d.start();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        startForeground(NOTE_IDLE, idleNote()); // every startForegroundService() needs it
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        alive = false;
        listening = false;
        discovering = false;
        status = "Stopped";
        closeQuietly(server);
        DatagramSocket d = disc;
        if (d != null) d.close();
        CastSession s = current;
        if (s != null) s.stop("receiver stopped");
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    // ------------------------------------------------------------------ TCP 47800

    private void acceptLoop() {
        int attempt = 0;
        while (alive) {
            ServerSocket ss = null;
            try {
                ss = new ServerSocket();
                ss.setReuseAddress(true);
                ss.bind(new InetSocketAddress(CastSession.PORT), 4);
                server = ss;
                listening = true;
                status = "Ready";
                attempt = 0;
                Log.i(TAG, "listening on TCP " + CastSession.PORT + " as '" + name + "'");
                while (alive) {
                    Socket s = ss.accept(); // blocks; no wake-ups while idle
                    CastSession cur = current;
                    if (cur != null && !cur.isEnded()) {
                        CastSession.rejectBusy(s, name, id);
                        continue;
                    }
                    Log.i(TAG, "connection from " + s.getRemoteSocketAddress());
                    CastSession ns = new CastSession(s, this, name, id);
                    current = ns;
                    ns.start();
                }
            } catch (IOException | RuntimeException e) {
                listening = false;
                if (!alive) break;
                status = "Listener error: " + e.getMessage();
                Log.w(TAG, "listener: " + e);
                sleep(Math.min(60_000, 2000L << Math.min(5, attempt++)));
            } finally {
                closeQuietly(ss);
            }
        }
    }

    // ------------------------------------------------------------- UDP 47801

    /** QUERY -> unicast ANNOUNCE (PROTOCOL 10). No beacon: it would wake the CPU every 2 s. */
    private void discoveryLoop() {
        int attempt = 0;
        byte[] buf = new byte[2048];
        DatagramPacket p = new DatagramPacket(buf, buf.length);
        while (alive) {
            DatagramSocket ds = null;
            try {
                ds = new DatagramSocket(null);
                ds.setReuseAddress(true);
                ds.setBroadcast(true);
                ds.bind(new InetSocketAddress(CastSession.DISCOVERY_PORT));
                disc = ds;
                discovering = true;
                attempt = 0;
                while (alive) {
                    p.setData(buf, 0, buf.length);
                    ds.receive(p); // blocks
                    int n = p.getLength();
                    if (n >= 5 && buf[0] == 'P' && buf[1] == 'X' && buf[2] == 'C' && buf[3] == '1' && buf[4] == 1) {
                        SocketAddress src = p.getSocketAddress();
                        byte[] out = announce(localIpTowards(src));
                        ds.send(new DatagramPacket(out, out.length, src));
                        Log.i(TAG, "discovery: answered " + src);
                    }
                }
            } catch (IOException | RuntimeException e) {
                discovering = false;
                if (!alive) break;
                Log.w(TAG, "discovery: " + e);
                sleep(Math.min(60_000, 2000L << Math.min(5, attempt++)));
            } finally {
                if (ds != null) ds.close();
            }
        }
    }

    private byte[] announce(String ip) {
        JSONObject j = new JSONObject();
        try {
            j.put("ver", 1);
            j.put("name", name);
            j.put("id", id);
            j.put("ip", ip == null ? "" : ip);
            j.put("port", CastSession.PORT);
            j.put("video", CastSession.videoCaps());
            j.put("audio", new JSONArray().put("pcm_s16le"));
            CastSession s = current;
            j.put("busy", s != null && !s.isEnded());
        } catch (JSONException ignored) {
        }
        byte[] js = j.toString().getBytes(StandardCharsets.UTF_8);
        byte[] out = new byte[5 + js.length];
        out[0] = 'P';
        out[1] = 'X';
        out[2] = 'C';
        out[3] = '1';
        out[4] = 2; // ANNOUNCE
        System.arraycopy(js, 0, out, 5, js.length);
        return out;
    }

    private static String localIpTowards(SocketAddress dst) {
        try (DatagramSocket u = new DatagramSocket()) {
            u.connect(dst);
            InetAddress a = u.getLocalAddress();
            return a == null ? null : a.getHostAddress();
        } catch (IOException | RuntimeException e) {
            return null;
        }
    }

    // ------------------------------------------------------------ session host

    @Override
    public void onHello(CastSession s) {
        status = "Casting from " + s.senderName;
        main.post(() -> launchCast(s));
    }

    @Override
    public void onEnded(CastSession s) {
        if (current == s) current = null;
        status = listening ? "Ready" : status;
        main.post(() -> {
            NotificationManager nm = getSystemService(NotificationManager.class);
            if (nm != null) nm.cancel(NOTE_LIVE);
        });
    }

    private void launchCast(CastSession s) {
        if (s.isEnded() || current != s) return;
        Intent i = new Intent(this, CastActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_NO_ANIMATION);
        boolean saw = Settings.canDrawOverlays(this);
        Log.i(TAG, "starting the cast screen (background-start exemption SYSTEM_ALERT_WINDOW=" + saw + ")");
        try {
            startActivity(i);
        } catch (RuntimeException e) {
            Log.w(TAG, "startActivity: " + e);
        }
        if (!saw) {
            // Fallback: a full-screen intent (BAL-exempt) in case the direct start was blocked.
            try {
                NotificationManager nm = getSystemService(NotificationManager.class);
                nm.createNotificationChannel(new NotificationChannel(CH_LIVE, "PixaCast session",
                        NotificationManager.IMPORTANCE_HIGH));
                PendingIntent pi = PendingIntent.getActivity(this, 0, i,
                        PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
                Notification n = new Notification.Builder(this, CH_LIVE)
                        .setSmallIcon(R.drawable.ic_launcher)
                        .setContentTitle("PixaCast")
                        .setContentText("Casting from " + s.senderName)
                        .setCategory(Notification.CATEGORY_CALL)
                        .setFullScreenIntent(pi, true)
                        .setContentIntent(pi)
                        .setAutoCancel(true)
                        .build();
                nm.notify(NOTE_LIVE, n);
            } catch (RuntimeException e) {
                Log.w(TAG, "full-screen intent: " + e);
            }
        }
    }

    // ----------------------------------------------------------------- helpers

    private Notification idleNote() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null && nm.getNotificationChannel(CH_IDLE) == null) {
            NotificationChannel ch = new NotificationChannel(CH_IDLE, "PixaCast receiver",
                    NotificationManager.IMPORTANCE_MIN);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
        return new Notification.Builder(this, CH_IDLE)
                .setSmallIcon(R.drawable.ic_launcher)
                .setContentTitle("PixaCast")
                .setContentText("Ready to receive on port " + CastSession.PORT)
                .setOngoing(true)
                .setShowWhen(false)
                .build();
    }

    private String receiverId() {
        SharedPreferences p = getSharedPreferences("cast", MODE_PRIVATE);
        String v = p.getString("id", null);
        if (v != null && v.length() == 32) return v;
        byte[] b = new byte[16];
        new SecureRandom().nextBytes(b);
        StringBuilder sb = new StringBuilder(32);
        for (byte x : b) sb.append(String.format("%02x", x & 0xff));
        v = sb.toString();
        p.edit().putString("id", v).apply();
        return v;
    }

    private static void closeQuietly(ServerSocket s) {
        if (s == null) return;
        try {
            s.close();
        } catch (IOException ignored) {
        }
    }

    private static void sleep(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {
        }
    }
}
