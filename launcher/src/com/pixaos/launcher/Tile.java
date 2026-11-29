package com.pixaos.launcher;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapShader;
import android.graphics.BlurMaskFilter;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorFilter;
import android.graphics.LightingColorFilter;
import android.graphics.LinearGradient;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.RadialGradient;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.text.TextPaint;
import android.text.TextUtils;
import android.view.View;
import android.view.ViewParent;
import android.view.animation.DecelerateInterpolator;

import java.util.HashMap;

/**
 * One launcher card. The whole rest look (gradient card, bevel, icon or glyph,
 * label) is rendered ONCE in software into {@link #face} (dithered once, round
 * corners baked into its alpha) and then moved into a HARDWARE bitmap: the pixels
 * live only in the GPU texture, no CPU copy is kept (~2 MB less PSS); a frame then
 * costs one drawBitmap. (A hardware bitmap behind a BitmapShader loses its round
 * corners on this Mali, so opaque RGB_565 faces are only the software fallback.)
 * The Mali-450 is fill/shader bound: no
 * per-frame gradients, paths or dithering here. Focus adds a shared nine-slice
 * bitmap per corner radius (glow + accent ring underneath, ~60 KB whatever the
 * card size) and a colour-filter lift of the face. Visual focus is driven by
 * {@link #setActive} from FocusGrid.
 */
final class Tile extends View {

    interface Host {
        void onTileFocused(Tile t);

        void onTileClicked(Tile t);
    }

    static final int HERO = 0;
    static final int SMALL = 1;

    static final float SCALE_SMALL = 1.08f;
    static final float SCALE_HERO = 1.04f;
    static final int FOCUS_MS = 140;
    /** Focus ring colour: a saturated cyan that reads on dark and light content alike. */
    static final int ACCENT = 0xFF3CC4FF;
    private static final int RING_GAP = 0xFF040812;
    private static final DecelerateInterpolator DECEL = new DecelerateInterpolator();

    /** Experiment switches (debug.pixa.* system properties, read once in HomeActivity). */
    static boolean hwBitmaps = true;
    static boolean glow = true;
    /** Opaque RGB_565 faces drawn as a textured round rect (false = ARGB face, drawBitmap). */
    static boolean opaqueFaces = false;

    /** Focused face: a slight, cool lift of every colour (no extra bitmap, no extra pass). */
    private static final ColorFilter LIFT = new LightingColorFilter(0xFFFFFFFF, 0x0E1218);

    /** Immutable description of a tile; built off the main thread by AppRepo. */
    static final class Spec {
        String key;          // unique, stable across refreshes
        String label;
        int style = SMALL;
        int glyph = -1;      // >= 0: draw a Glyphs icon instead of an app image
        Intent intent;       // what to start
        String pkg;          // app tiles: package (for app-info / fallback launch)
        ComponentName cn;    // app tiles: activity used for banner/icon
        int brand;           // optional brand colour (0 = derive from icon)

        String signature() {
            return key + '|' + label + '|' + (cn == null ? "" : cn.flattenToShortString());
        }
    }

    final Spec spec;
    private final Host host;
    private final float d; // density
    /** Focus scale: grows a card by at most ~11 px per side, so a wide card never reaches its neighbour. */
    private float scale;
    private final float maxScale;

    private Bitmap image;
    private boolean banner;
    private boolean active;
    private String badge;
    private int tint; // 0 = default navy

    /** Pre-rendered rest look; null = render on next draw. */
    private Bitmap face;
    /** Draws an opaque face clipped to the card's round rect. */
    private Paint facePaint;
    /** Shared focus decoration (glow + ring) for this corner radius, as a nine-slice. */
    private Deco deco;

    private final Paint bmpPaint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Paint badgePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final TextPaint badgeText = new TextPaint(Paint.ANTI_ALIAS_FLAG);
    private final RectF rect = new RectF();
    private final float radius;
    private final int margin;

    Tile(Context ctx, Spec spec, Host host) {
        super(ctx);
        this.spec = spec;
        this.host = host;
        d = ctx.getResources().getDisplayMetrics().density;
        boolean hero = spec.style == HERO;
        maxScale = hero ? SCALE_HERO : SCALE_SMALL;
        scale = maxScale;
        radius = (hero ? 18 : 14) * d;
        margin = Math.round(24 * d);

        badgePaint.setColor(ACCENT);
        badgeText.setColor(0xFF04101C);
        badgeText.setTextAlign(Paint.Align.CENTER);
        badgeText.setTextSize(13f * d);
        badgeText.setTypeface(Typeface.DEFAULT_BOLD);

        if (spec.brand != 0) setTint(spec.brand);

        setFocusable(true);
        setFocusableInTouchMode(false);
        setRevealOnFocusHint(false); // never let ScrollView auto-jump; FocusGrid scrolls
        setDefaultFocusHighlightEnabled(false); // no framework overlay on top of our ring
        setClickable(true);
        setContentDescription(spec.label);
        setOnClickListener(v -> host.onTileClicked(this));
        setWillNotDraw(false);
    }

    boolean isApp() {
        return spec.pkg != null;
    }

    boolean hasImage() {
        return image != null;
    }

    float focusScale() {
        return scale;
    }

    /** Card tint derived from the app icon (or brand colour). */
    void setTint(int color) {
        float[] hsv = new float[3];
        Color.colorToHSV(color, hsv);
        int t = (hsv[1] < 0.18f || hsv[2] < 0.12f) ? 0 : color; // grey/black icon: keep navy
        if (t == tint) return;
        tint = t;
        dropFace();
    }

    void setImage(Bitmap bmp, boolean isBanner) {
        image = bmp;
        banner = isBanner && bmp != null;
        dropFace();
    }

    void setBadge(String text) {
        if (TextUtils.equals(text, badge)) return;
        badge = text;
        invalidate();
    }

    /** Forget the rendered face (memory trim / content change); it is rebuilt on next draw. */
    void dropFace() {
        face = null;
        facePaint = null;
        invalidate();
    }

    void setActive(boolean on, boolean animate) {
        if (active == on) return;
        active = on;
        if (on) {
            ViewParent p = getParent();
            if (p instanceof HomeActivity.Strip) ((HomeActivity.Strip) p).drawLast(this);
        }
        invalidate();
        float s = on ? scale : 1f;
        animate().cancel();
        if (animate && isLaidOut()) {
            // No withLayer(): scale is a RenderNode property, the display list is replayed.
            animate().scaleX(s).scaleY(s).setDuration(FOCUS_MS).setInterpolator(DECEL).start();
        } else {
            setScaleX(s);
            setScaleY(s);
        }
    }

    boolean isActive() {
        return active;
    }

    /** Short press feedback before launching. */
    void pulse() {
        animate().cancel();
        animate().scaleX(1.02f).scaleY(1.02f).setDuration(70).setInterpolator(DECEL)
                .withEndAction(() -> {
                    float s = active ? scale : 1f;
                    animate().scaleX(s).scaleY(s).setDuration(110).setInterpolator(DECEL).start();
                }).start();
    }

    @Override
    protected void onFocusChanged(boolean gain, int dir, Rect prev) {
        super.onFocusChanged(gain, dir, prev);
        if (gain) host.onTileFocused(this);
    }

    @Override
    public boolean hasOverlappingRendering() {
        return false;
    }

    @Override
    protected void onSizeChanged(int w, int h, int ow, int oh) {
        super.onSizeChanged(w, h, ow, oh);
        face = null;
        facePaint = null;
        if (w > 0) {
            scale = Math.min(maxScale, 1f + 22f * d / w);
            if (active) {
                animate().cancel();
                setScaleX(scale);
                setScaleY(scale);
            }
        }
    }

    @Override
    protected void onDraw(Canvas c) {
        final int w = getWidth(), h = getHeight();
        if (w <= 0 || h <= 0) return;
        if (face == null) {
            face = renderFace(w, h);
            facePaint = null;
            if (getContext() instanceof HomeActivity) ((HomeActivity) getContext()).onFaceRendered();
        }
        if (active) {
            if (deco == null) deco = decoFor(radius, margin, d);
            deco.draw(c, -margin, -margin, w + margin, h + margin, bmpPaint);
        }
        if (face.getConfig() == Bitmap.Config.RGB_565) {
            if (facePaint == null) {
                facePaint = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
                facePaint.setShader(new BitmapShader(face, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP));
            }
            facePaint.setColorFilter(active ? LIFT : null);
            c.drawRoundRect(0, 0, w, h, radius, radius, facePaint);
        } else {
            bmpPaint.setColorFilter(active ? LIFT : null);
            c.drawBitmap(face, 0, 0, bmpPaint);
            bmpPaint.setColorFilter(null);
        }

        if (badge != null) {
            float tw = badgeText.measureText(badge) + 18 * d;
            float bh = 22 * d;
            float r = w - 10 * d, t = 10 * d;
            rect.set(r - tw, t, r, t + bh);
            c.drawRoundRect(rect, bh / 2f, bh / 2f, badgePaint);
            c.drawText(badge, rect.centerX(), rect.centerY() + 4.6f * d, badgeText);
        }
    }

    // ------------------------------------------------------------ rendering

    /** {top, bottom, glow} card colours. */
    private int[] palette(boolean hero) {
        if (tint == 0) {
            return hero ? new int[]{0xFF26385A, 0xFF121B2E, 0xFF3A6FB8}
                    : new int[]{0xFF223352, 0xFF141E33, 0xFF2E5A96};
        }
        float[] hsv = new float[3];
        Color.colorToHSV(tint, hsv);
        float hu = hsv[0], s = Math.min(0.92f, hsv[1]);
        if (hero) {
            return new int[]{
                    Color.HSVToColor(new float[]{hu, s * 0.78f, 0.40f}),
                    Color.HSVToColor(new float[]{hu, s * 0.85f, 0.13f}),
                    Color.HSVToColor(new float[]{hu, s * 0.95f, 0.85f})};
        }
        return new int[]{
                Color.HSVToColor(new float[]{hu, s * 0.70f, 0.32f}),
                Color.HSVToColor(new float[]{hu, s * 0.80f, 0.16f}),
                Color.HSVToColor(new float[]{hu, s * 0.90f, 0.70f})};
    }

    private static String subtitle(String pkg) {
        if (pkg == null) return "";
        if (pkg.startsWith("com.netflix")) return "Series & films";
        if (pkg.startsWith("com.google.android.youtube")) return "Videos, music & live";
        if (pkg.contains("prime") || pkg.contains("amazonvideo")) return "Prime Video";
        if (pkg.contains("hotstar") || pkg.contains("disney")) return "Movies & sport";
        return "Stream now";
    }

    private Bitmap renderFace(int w, int h) {
        final boolean hero = spec.style == HERO;
        // A small card stretched over a third of the row (few apps) gets the hero layout:
        // icon on the left, label beside it, instead of a lonely icon in a wide box.
        final boolean wide = !hero && w >= 300 * d;
        final boolean opaque = opaqueFaces;
        Bitmap b;
        try {
            b = Bitmap.createBitmap(w, h, opaque ? Bitmap.Config.RGB_565 : Bitmap.Config.ARGB_8888);
        } catch (Throwable t) {
            return Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        }
        Canvas c = new Canvas(b);
        int[] pal = palette(hero);
        RectF card = new RectF(0, 0, w, h);

        // Card body (dithered once, here, instead of every frame on the GPU). An opaque
        // face is filled edge to edge: the round corners are cut when it is drawn.
        Paint p = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.DITHER_FLAG);
        p.setShader(hero || wide
                ? new LinearGradient(0, 0, w * 0.45f, h, pal[0], pal[1], Shader.TileMode.CLAMP)
                : new LinearGradient(0, 0, 0, h, pal[0], pal[1], Shader.TileMode.CLAMP));
        if (opaque) c.drawRect(card, p);
        else c.drawRoundRect(card, radius, radius, p);

        float iconS = hero ? Math.round(h * 0.575f) : 52 * d;
        float lead = hero ? 40 * d : 26 * d;
        float textX = lead + iconS + (hero ? 32 : 22) * d; // label column (hero / wide)
        float icx, icy;
        if (hero || wide) {
            icx = lead + iconS / 2f;
            icy = h / 2f;
        } else {
            icx = w / 2f;
            icy = (h - 34 * d) / 2f + 4 * d;
        }

        // Soft brand light behind the icon.
        int gc = pal[2];
        p.setShader(new RadialGradient(icx, icy, hero || wide ? h * 1.05f : h * 0.75f,
                new int[]{(gc & 0x00FFFFFF) | (hero ? 0x66000000 : (wide ? 0x48000000 : 0x30000000)),
                        gc & 0x00FFFFFF},
                null, Shader.TileMode.CLAMP));
        if (opaque) c.drawRect(card, p);
        else c.drawRoundRect(card, radius, radius, p);

        // Bevel: a hairline of light along the top edge, fading out downwards.
        Paint bevel = new Paint(Paint.ANTI_ALIAS_FLAG);
        bevel.setStyle(Paint.Style.STROKE);
        bevel.setStrokeWidth(1.4f * d);
        bevel.setShader(new LinearGradient(0, 0, 0, h * 0.7f, 0x40FFFFFF, 0x00FFFFFF, Shader.TileMode.CLAMP));
        float in = 0.7f * d;
        c.drawRoundRect(new RectF(in, in, w - in, h - in), radius - in, radius - in, bevel);

        // Icon / glyph / banner.
        if (spec.glyph >= 0) {
            Paint chip = new Paint(Paint.ANTI_ALIAS_FLAG);
            chip.setColor(0x1CFFFFFF);
            float cr = hero ? iconS * 0.56f : 27 * d;
            c.drawCircle(icx, icy, cr, chip);
            float gs = hero ? iconS * 0.67f : 34 * d;
            Paint gst = new Paint(Paint.ANTI_ALIAS_FLAG);
            gst.setStyle(Paint.Style.STROKE);
            gst.setStrokeWidth(2.5f * d);
            gst.setStrokeCap(Paint.Cap.ROUND);
            gst.setStrokeJoin(Paint.Join.ROUND);
            gst.setColor(0xFFF2F7FF);
            Paint gf = new Paint(Paint.ANTI_ALIAS_FLAG);
            gf.setColor(0xFFF2F7FF);
            Glyphs.draw(c, spec.glyph, icx - gs / 2f, icy - gs / 2f, gs, gst, gf, pal[0], -1);
        } else if (image != null && !banner) {
            RectF dst = new RectF(icx - iconS / 2f, icy - iconS / 2f, icx + iconS / 2f, icy + iconS / 2f);
            if (isDark(image)) {
                // A dark glyph-style icon (e.g. Speaker Mode) vanishes on a dark card: light plate.
                Paint plate = new Paint(Paint.ANTI_ALIAS_FLAG);
                plate.setColor(0xFFE4EAF3);
                float pr = iconS * 0.58f;
                c.drawRoundRect(new RectF(icx - pr, icy - pr, icx + pr, icy + pr),
                        pr * 0.42f, pr * 0.42f, plate);
            }
            drawShadow(c, image, dst);
            c.drawBitmap(image, null, dst, new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG));
        } else if (image != null) {
            // Banner only (no icon): inset on the dark card, never edge-to-edge.
            float pad = 10 * d;
            boolean side = hero || wide;
            float bh = side ? h - 2 * pad : h - 34 * d - pad;
            float bw = Math.min(side ? w * 0.42f : w - 2 * pad, bh * image.getWidth() / (float) image.getHeight());
            bh = bw * image.getHeight() / (float) image.getWidth();
            float left = side ? pad * 2 : (w - bw) / 2f;
            float top = side ? (h - bh) / 2f : pad + ((h - 34 * d - pad) - bh) / 2f;
            Paint bp = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
            BitmapShader bs = new BitmapShader(image, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
            Matrix m = new Matrix();
            m.setScale(bw / image.getWidth(), bh / image.getHeight());
            m.postTranslate(left, top);
            bs.setLocalMatrix(m);
            bp.setShader(bs);
            c.drawRoundRect(new RectF(left, top, left + bw, top + bh), 8 * d, 8 * d, bp);
            if (side) textX = left + bw + (hero ? 28 : 20) * d; // label column after the banner
        }

        // Labels.
        TextPaint tp = new TextPaint(Paint.ANTI_ALIAS_FLAG);
        tp.setColor(0xFFF5F8FD);
        if (hero) {
            float tx = textX;
            float avail = w - tx - 24 * d;
            tp.setTextSize(32 * d);
            tp.setTypeface(Typeface.create("sans-serif", Typeface.BOLD));
            tp.setShadowLayer(4 * d, 0, 1.5f * d, 0x66000000);
            String l = ellipsize(spec.label, tp, avail);
            c.drawText(l, tx, h / 2f + 2 * d, tp);
            tp.setTextSize(18 * d);
            tp.setTypeface(Typeface.create("sans-serif", Typeface.NORMAL));
            tp.setColor(0xFFCAD5E6);
            tp.clearShadowLayer();
            c.drawText(ellipsize(subtitle(spec.pkg), tp, avail), tx, h / 2f + 30 * d, tp);
        } else if (wide) {
            tp.setTextSize(21 * d);
            tp.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
            tp.setShadowLayer(3 * d, 0, 1f * d, 0x55000000);
            Paint.FontMetrics fm = tp.getFontMetrics();
            float base = h / 2f - (fm.ascent + fm.descent) / 2f;
            c.drawText(ellipsize(spec.label, tp, w - textX - 18 * d), textX, base, tp);
        } else {
            tp.setTextSize(18 * d);
            tp.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
            tp.setTextAlign(Paint.Align.CENTER);
            tp.setShadowLayer(3 * d, 0, 1f * d, 0x55000000);
            c.drawText(ellipsize(spec.label, tp, w - 18 * d), w / 2f, h - 15 * d, tp);
        }
        c.setBitmap(null);
        return maybeHardware(b);
    }

    private void drawShadow(Canvas c, Bitmap img, RectF dst) {
        try {
            Bitmap a = img.extractAlpha();
            Paint sp = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
            sp.setColor(0x73000000);
            sp.setMaskFilter(new BlurMaskFilter(6 * d, BlurMaskFilter.Blur.NORMAL));
            RectF s = new RectF(dst);
            s.offset(0, 3 * d);
            c.drawBitmap(a, null, s, sp);
            a.recycle();
        } catch (Throwable ignored) {
        }
    }

    /** A see-through icon whose opaque pixels are mostly dark (HSV value below ~0.4). */
    private static boolean isDark(Bitmap b) {
        try {
            int w = b.getWidth(), h = b.getHeight();
            int[] px = new int[w * h];
            b.getPixels(px, 0, w, 0, 0, w, h);
            int n = 0, dark = 0;
            for (int i = 0; i < px.length; i += 3) {
                int p = px[i];
                if ((p >>> 24) < 160) continue;
                // HSV value, not luma: saturated red (YouTube) is not "dark" on a navy card.
                int v = Math.max((p >> 16) & 0xFF, Math.max((p >> 8) & 0xFF, p & 0xFF));
                if (v < 100) dark++;
                n++;
            }
            int sampled = (px.length + 2) / 3;
            // Full-bleed dark icons (Netflix's black square) already contrast with the card.
            return n > sampled / 12 && n < sampled * 6 / 10 && dark * 100 >= n * 55;
        } catch (Throwable t) {
            return false;
        }
    }

    private static String ellipsize(String s, TextPaint tp, float avail) {
        if (s == null || avail <= 0) return "";
        return TextUtils.ellipsize(s, tp, avail, TextUtils.TruncateAt.END).toString();
    }

    private static Bitmap maybeHardware(Bitmap b) {
        if (!hwBitmaps) return b;
        try {
            Bitmap hb = b.copy(Bitmap.Config.HARDWARE, false);
            if (hb != null) {
                b.recycle();
                return hb;
            }
        } catch (Throwable ignored) {
        }
        return b;
    }

    /**
     * Focus glow + ring for a card corner radius, rendered once around a small virtual card
     * and drawn as a nine-slice: the corner slices hold the arcs (and the blur around
     * them), the edge slices are uniform along the edge and stretch to any card size.
     * The centre slice is never drawn: the face covers it.
     */
    static final class Deco {
        final Bitmap bmp;
        final int e; // slice size (from the bitmap edge)
        private static final Rect SRC = new Rect();
        private static final RectF DST = new RectF();

        Deco(Bitmap bmp, int e) {
            this.bmp = bmp;
            this.e = e;
        }

        void draw(Canvas c, float l, float t, float r, float b, Paint p) {
            int bw = bmp.getWidth(), bh = bmp.getHeight();
            int[] sx = {0, e, bw - e, bw};
            int[] sy = {0, e, bh - e, bh};
            float[] dx = {l, l + e, r - e, r};
            float[] dy = {t, t + e, b - e, b};
            for (int yi = 0; yi < 3; yi++) {
                for (int xi = 0; xi < 3; xi++) {
                    if (xi == 1 && yi == 1) continue;
                    SRC.set(sx[xi], sy[yi], sx[xi + 1], sy[yi + 1]);
                    DST.set(dx[xi], dy[yi], dx[xi + 1], dy[yi + 1]);
                    c.drawBitmap(bmp, SRC, DST, p);
                }
            }
        }
    }

    private static final HashMap<String, Deco> DECO = new HashMap<>();

    /** Cleared on density change / trim so it is rebuilt with the current settings. */
    static void clearShared() {
        DECO.clear();
    }

    private static Deco decoFor(float radius, int m, float d) {
        String key = "r" + radius + "m" + m;
        Deco hit = DECO.get(key);
        if (hit != null) return hit;

        // Inside the card, the corner slice must cover the arc plus the blur reach.
        int inner = (int) Math.ceil(radius + 24 * d);
        int e = m + inner;
        int vw = 2 * inner + 4; // virtual card: anything >= 2 * inner works
        Bitmap under = Bitmap.createBitmap(vw + 2 * m, vw + 2 * m, Bitmap.Config.ARGB_8888);
        Canvas c = new Canvas(under);
        RectF card = new RectF(m, m, m + vw, m + vw);
        Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
        if (glow) {
            p.setColor(0x9930B4FF);
            p.setMaskFilter(new BlurMaskFilter(12 * d, BlurMaskFilter.Blur.NORMAL));
            RectF g = grow(card, 5 * d);
            c.drawRoundRect(g, radius + 5 * d, radius + 5 * d, p);
            p.setMaskFilter(null);
        }
        p.setColor(ACCENT);
        RectF o = grow(card, 5 * d);
        c.drawRoundRect(o, radius + 5 * d, radius + 5 * d, p);
        p.setColor(RING_GAP);
        RectF i = grow(card, 2 * d);
        c.drawRoundRect(i, radius + 2 * d, radius + 2 * d, p);
        c.setBitmap(null);

        Deco out = new Deco(maybeHardware(under), e);
        DECO.put(key, out);
        return out;
    }

    private static RectF grow(RectF r, float by) {
        return new RectF(r.left - by, r.top - by, r.right + by, r.bottom + by);
    }
}
