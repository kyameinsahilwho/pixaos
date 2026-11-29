package com.pixaos.launcher;

import android.app.Activity;
import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.util.Collections;

/**
 * Connect > PixaCast: how to cast from the laptop, the projector's current IP and the
 * listener status. One card, nothing to focus: BACK (or OK) returns home.
 */
public final class CastInfoActivity extends Activity {
    private final Handler h = new Handler(Looper.getMainLooper());
    private float d;
    private TextView state, cmd, detail, overlay;
    private Dot dot;

    private final Runnable tick = new Runnable() {
        @Override
        public void run() {
            update();
            h.postDelayed(this, 1000);
        }
    };

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        d = getResources().getDisplayMetrics().density;
        CastService.ensureRunning(this);

        FrameLayout root = new FrameLayout(this);
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setPadding(dp(48), dp(40), dp(48), dp(36));
        GradientDrawable bg = new GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM,
                new int[]{0xFF223352, 0xFF141E33});
        bg.setCornerRadius(dp(20));
        bg.setStroke(Math.max(1, dp(1)), 0x2EFFFFFF);
        card.setBackground(bg);

        LinearLayout head = new LinearLayout(this);
        head.setOrientation(LinearLayout.HORIZONTAL);
        head.setGravity(Gravity.CENTER_VERTICAL);
        head.addView(new Icon(this), new LinearLayout.LayoutParams(dp(72), dp(72)));
        TextView title = text(38, 0xFFFFFFFF);
        title.setText("PixaCast");
        title.setTypeface(Typeface.create("sans-serif-light", Typeface.NORMAL));
        LinearLayout.LayoutParams tlp = wrap();
        tlp.leftMargin = dp(22);
        head.addView(title, tlp);
        card.addView(head);

        LinearLayout st = new LinearLayout(this);
        st.setOrientation(LinearLayout.HORIZONTAL);
        st.setGravity(Gravity.CENTER_VERTICAL);
        dot = new Dot(this);
        st.addView(dot, new LinearLayout.LayoutParams(dp(14), dp(14)));
        state = text(22, 0xFFF2F7FF);
        LinearLayout.LayoutParams slp = wrap();
        slp.leftMargin = dp(12);
        st.addView(state, slp);
        LinearLayout.LayoutParams stlp = wrap();
        stlp.topMargin = dp(26);
        card.addView(st, stlp);

        TextView hint = text(19, 0xFFC6D2E4);
        hint.setText("On your laptop run:");
        LinearLayout.LayoutParams hlp = wrap();
        hlp.topMargin = dp(26);
        card.addView(hint, hlp);

        cmd = text(28, 0xFFFFFFFF);
        cmd.setTypeface(Typeface.MONOSPACE);
        cmd.setPadding(dp(20), dp(12), dp(20), dp(12));
        GradientDrawable pill = new GradientDrawable();
        pill.setColor(0xFF0A1222);
        pill.setCornerRadius(dp(10));
        pill.setStroke(Math.max(1, dp(1)), 0x335AC8FA);
        cmd.setBackground(pill);
        LinearLayout.LayoutParams clp = wrap();
        clp.topMargin = dp(10);
        card.addView(cmd, clp);

        detail = text(16, 0xFF8E9BB0);
        LinearLayout.LayoutParams dlp = wrap();
        dlp.topMargin = dp(24);
        card.addView(detail, dlp);

        overlay = text(15, 0xFF8E9BB0);
        LinearLayout.LayoutParams olp = wrap();
        olp.topMargin = dp(6);
        card.addView(overlay, olp);

        TextView back = text(15, 0xFF5D6B80);
        back.setText("Press BACK to return");
        LinearLayout.LayoutParams blp = wrap();
        blp.topMargin = dp(22);
        card.addView(back, blp);

        root.addView(card, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER));
        setContentView(root);
    }

    @Override
    protected void onResume() {
        super.onResume();
        h.removeCallbacks(tick);
        tick.run();
    }

    @Override
    protected void onPause() {
        super.onPause();
        h.removeCallbacks(tick);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        int c = e.getKeyCode();
        if (c == KeyEvent.KEYCODE_DPAD_CENTER || c == KeyEvent.KEYCODE_ENTER) {
            if (e.getAction() == KeyEvent.ACTION_UP) finish();
            return true;
        }
        return super.dispatchKeyEvent(e);
    }

    private void update() {
        String ip = wifiIp();
        CastSession s = CastService.current;
        boolean live = s != null && !s.isEnded() && s.helloOk;
        int col;
        String st;
        if (live) {
            st = "Casting from " + s.senderName;
            col = Tile.ACCENT;
        } else if (CastService.listening && ip != null) {
            st = "Ready to receive";
            col = 0xFF5BE49B;
        } else if (ip == null) {
            st = "Connect the projector to Wi-Fi first";
            col = 0xFFFFB454;
        } else {
            st = "Receiver not running · " + CastService.status;
            col = 0xFFFFB454;
        }
        state.setText(st);
        dot.setColor(col);
        cmd.setText("pixacast --to " + (ip == null ? "<projector-ip>" : ip));
        detail.setText(CastService.deviceName(this) + "   ·   TCP " + CastSession.PORT
                + (CastService.listening ? " listening" : " closed") + "   ·   discovery UDP "
                + CastSession.DISCOVERY_PORT + (CastService.discovering ? " on" : " off"));
        overlay.setText(Settings.canDrawOverlays(this)
                ? "Casts open over any app (pop-up permission granted)"
                : "Casts open only from home: run 'adb shell appops set com.pixaos.launcher SYSTEM_ALERT_WINDOW allow'");
    }

    /** IPv4 of the active network (Wi-Fi on this projector), else of wlan0. */
    private String wifiIp() {
        try {
            ConnectivityManager cm = getSystemService(ConnectivityManager.class);
            Network n = cm == null ? null : cm.getActiveNetwork();
            LinkProperties lp = n == null ? null : cm.getLinkProperties(n);
            if (lp != null) {
                for (LinkAddress la : lp.getLinkAddresses()) {
                    InetAddress a = la.getAddress();
                    if (a instanceof Inet4Address && !a.isLoopbackAddress()) return a.getHostAddress();
                }
            }
            for (NetworkInterface ni : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!ni.isUp() || ni.isLoopback()) continue;
                for (InetAddress a : Collections.list(ni.getInetAddresses())) {
                    if (a instanceof Inet4Address && !a.isLinkLocalAddress()) return a.getHostAddress();
                }
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private TextView text(int sp, int color) {
        TextView t = new TextView(this);
        t.setTextSize(TypedValue.COMPLEX_UNIT_DIP, sp);
        t.setTextColor(color);
        t.setIncludeFontPadding(false);
        return t;
    }

    private static LinearLayout.LayoutParams wrap() {
        return new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
    }

    private int dp(float v) {
        return Math.round(v * d);
    }

    /** The PixaCast glyph, drawn like the Connect tile's. */
    private static final class Icon extends View {
        private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);

        Icon(Context c) {
            super(c);
            float dd = c.getResources().getDisplayMetrics().density;
            stroke.setStyle(Paint.Style.STROKE);
            stroke.setStrokeWidth(3.5f * dd);
            stroke.setStrokeCap(Paint.Cap.ROUND);
            stroke.setStrokeJoin(Paint.Join.ROUND);
            stroke.setColor(0xFFF2F7FF);
            fill.setColor(0xFFF2F7FF);
        }

        @Override
        protected void onDraw(Canvas c) {
            float s = Math.min(getWidth(), getHeight());
            Glyphs.draw(c, Glyphs.PIXACAST, (getWidth() - s) / 2f, (getHeight() - s) / 2f, s, stroke, fill, 0, -1);
        }
    }

    private static final class Dot extends View {
        private final Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);

        Dot(Context c) {
            super(c);
        }

        void setColor(int col) {
            if (p.getColor() == col) return;
            p.setColor(col);
            invalidate();
        }

        @Override
        protected void onDraw(Canvas c) {
            float r = Math.min(getWidth(), getHeight()) / 2f;
            c.drawCircle(getWidth() / 2f, getHeight() / 2f, r, p);
        }
    }
}
