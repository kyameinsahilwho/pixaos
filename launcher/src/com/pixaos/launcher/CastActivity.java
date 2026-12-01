package com.pixaos.launcher;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.TextView;

/**
 * Full-screen PixaCast playback: a SurfaceView (hardware video plane) for the decoder,
 * a 2 s "PixaCast - <sender>" OSD and a MENU/INFO stats overlay. BACK (or leaving with HOME)
 * ends the cast with BYE; the sender's BYE or a dropped link finishes this screen, which
 * reveals whatever task was in front before (or home).
 */
public final class CastActivity extends Activity implements SurfaceHolder.Callback {
    private static final String TAG = CastSession.TAG;

    private final Handler h = new Handler(Looper.getMainLooper());
    private CastSession session;
    private SurfaceView sv;
    private TextView osd, stats;
    private boolean surfaceOk, statsOn, ending;
    private float d;
    private AudioManager am;
    private AudioFocusRequest focus;
    private int seekKey;
    private long seekStarted;

    private final Runnable hideOsd = () -> osd.animate().alpha(0f).setDuration(400).start();
    private final Runnable repeatSeek = new Runnable() {
        @Override
        public void run() {
            if (seekKey == 0 || !hasWindowFocus() || !sendSeek(seekKey)) {
                stopSeeking();
                return;
            }
            long held = SystemClock.uptimeMillis() - seekStarted;
            h.postDelayed(this, held >= 3000 ? 140 : held >= 1500 ? 240 : 360);
        }
    };
    private final Runnable tickStats = new Runnable() {
        @Override
        public void run() {
            CastSession s = session;
            if (!statsOn || s == null) return;
            stats.setText(s.overlay);
            h.postDelayed(this, 1000);
        }
    };

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        d = getResources().getDisplayMetrics().density;
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
                | WindowManager.LayoutParams.FLAG_FULLSCREEN);
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(0xFF000000);
        sv = new SurfaceView(this);
        sv.getHolder().addCallback(this);
        root.addView(sv, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER));

        osd = card(20);
        FrameLayout.LayoutParams olp = new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP | Gravity.START);
        olp.leftMargin = dp(64);
        olp.topMargin = dp(36);
        root.addView(osd, olp);

        stats = card(15);
        stats.setTypeface(Typeface.MONOSPACE);
        stats.setVisibility(View.GONE);
        FrameLayout.LayoutParams slp = new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM | Gravity.START);
        slp.leftMargin = dp(64);
        slp.bottomMargin = dp(36);
        root.addView(stats, slp);

        root.setSystemUiVisibility(View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        setContentView(root);
        am = getSystemService(AudioManager.class);
        attach(CastService.current);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        CastSession s = CastService.current;
        if (s != null && s != session) {
            stopSeeking();
            CastSession old = session;
            if (old != null) {
                old.onEndUi = null;
                old.setSurface(null);
            }
            ending = false;
            attach(s);
        }
    }

    private void attach(final CastSession s) {
        if (s == null || s.isEnded()) {
            Log.i(TAG, "cast screen: no live session");
            finishCast();
            return;
        }
        session = s;
        s.onEndUi = () -> {
            if (session == s) {
                session = null;
                finishCast();
            }
        };
        s.onConfigUi = () -> {
            if (session == s) applyAspect();
        };
        osd.setText("PixaCast  ·  " + s.senderName);
        osd.animate().cancel();
        osd.setAlpha(1f);
        h.removeCallbacks(hideOsd);
        h.postDelayed(hideOsd, 2000);
        applyAspect();
        if (surfaceOk) s.setSurface(sv.getHolder().getSurface());
        if (s.isEnded()) finishCast(); // ended while we were wiring up
    }

    /** Letterbox / pillarbox the video inside the panel. */
    private void applyAspect() {
        CastSession s = session;
        if (s == null || !s.configured) return;
        View root = (View) sv.getParent();
        int pw = root.getWidth() > 0 ? root.getWidth() : getResources().getDisplayMetrics().widthPixels;
        int ph = root.getHeight() > 0 ? root.getHeight() : getResources().getDisplayMetrics().heightPixels;
        int w = pw, hh = ph;
        if (s.vw > 0 && s.vh > 0) {
            if ((long) pw * s.vh > (long) ph * s.vw) w = (int) ((long) ph * s.vw / s.vh);
            else hh = (int) ((long) pw * s.vh / s.vw);
        }
        FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) sv.getLayoutParams();
        if (lp.width != w || lp.height != hh) {
            lp.width = w;
            lp.height = hh;
            sv.setLayoutParams(lp);
        }
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (am != null) {
            focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                            .build())
                    .setOnAudioFocusChangeListener(fc -> { /* the cast keeps playing */ }, h)
                    .build();
            try {
                am.requestAudioFocus(focus); // pauses whatever was playing before
            } catch (RuntimeException ignored) {
            }
        }
    }

    @Override
    protected void onStop() {
        stopSeeking();
        super.onStop();
        if (am != null && focus != null) {
            try {
                am.abandonAudioFocusRequest(focus);
            } catch (RuntimeException ignored) {
            }
        }
        // Left with HOME (or covered by another app): a hidden cast has no point.
        if (!isFinishing()) endCast("user");
    }

    @Override
    protected void onDestroy() {
        h.removeCallbacksAndMessages(null);
        CastSession s = session;
        session = null;
        if (s != null) {
            s.onEndUi = null;
            s.onConfigUi = null;
            s.stop("user");
        }
        super.onDestroy();
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        boolean down = e.getAction() == KeyEvent.ACTION_DOWN;
        int key = e.getKeyCode();
        switch (key) {
            case KeyEvent.KEYCODE_BACK:
            case KeyEvent.KEYCODE_ESCAPE:
                if (!down && !e.isCanceled()) endCast("user");
                return true;
            case KeyEvent.KEYCODE_MENU:
            case KeyEvent.KEYCODE_INFO:
            case KeyEvent.KEYCODE_GUIDE:
                if (down && e.getRepeatCount() == 0) toggleStats();
                return true;
            case KeyEvent.KEYCODE_DPAD_LEFT:
            case KeyEvent.KEYCODE_DPAD_RIGHT:
                if (down && e.getRepeatCount() == 0) {
                    stopSeeking();
                    if (sendSeek(key)) {
                        seekKey = key;
                        seekStarted = SystemClock.uptimeMillis();
                        h.postDelayed(repeatSeek, 500);
                    }
                } else if (e.getAction() == KeyEvent.ACTION_UP && seekKey == key) {
                    stopSeeking();
                }
                return true;
            case KeyEvent.KEYCODE_DPAD_CENTER:
            case KeyEvent.KEYCODE_ENTER:
            case KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE:
                if (down && e.getRepeatCount() == 0 && session != null) {
                    session.mediaControl(CastSession.MEDIA_TOGGLE);
                }
                return true;
            case KeyEvent.KEYCODE_DPAD_UP:
            case KeyEvent.KEYCODE_DPAD_DOWN:
                return true; // nothing to navigate; volume and HOME keep their system meaning
            default:
                return super.dispatchKeyEvent(e);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (!focused) stopSeeking();
    }

    private boolean sendSeek(int key) {
        return session != null && session.mediaControl(key == KeyEvent.KEYCODE_DPAD_LEFT
                ? CastSession.MEDIA_BACK : CastSession.MEDIA_FORWARD);
    }

    private void stopSeeking() {
        seekKey = 0;
        h.removeCallbacks(repeatSeek);
    }

    private void toggleStats() {
        statsOn = !statsOn;
        h.removeCallbacks(tickStats);
        if (statsOn) {
            CastSession s = session;
            stats.setText(s == null ? "" : s.overlay);
            stats.setVisibility(View.VISIBLE);
            h.postDelayed(tickStats, 1000);
        } else {
            stats.setVisibility(View.GONE);
        }
    }

    private void endCast(String reason) {
        CastSession s = session;
        session = null;
        if (s != null) {
            s.onEndUi = null;
            s.onConfigUi = null;
            Log.i(TAG, "cast screen: ending session (" + reason + ")");
            s.stop(reason);
        }
        finishCast();
    }

    private void finishCast() {
        if (ending) return;
        stopSeeking();
        ending = true;
        finish();
        overridePendingTransition(0, 0);
    }

    // ---------------------------------------------------------------- surface

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        surfaceOk = true;
        CastSession s = session;
        if (s != null) s.setSurface(holder.getSurface());
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        surfaceOk = false;
        CastSession s = session;
        if (s != null) s.setSurface(null); // waits until the decoder has released it
    }

    // ------------------------------------------------------------------- look

    /** Small dark navy card with a hairline, like the launcher's tiles. */
    private TextView card(int sp) {
        TextView t = new TextView(this);
        t.setTextSize(TypedValue.COMPLEX_UNIT_DIP, sp);
        t.setTextColor(0xFFF2F7FF);
        t.setPadding(dp(18), dp(10), dp(18), dp(10));
        GradientDrawable g = new GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM,
                new int[]{0xEE223352, 0xEE141E33});
        g.setCornerRadius(dp(12));
        g.setStroke(Math.max(1, dp(1)), 0x33FFFFFF);
        t.setBackground(g);
        return t;
    }

    private int dp(float v) {
        return Math.round(v * d);
    }
}
