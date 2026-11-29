package com.pixaos.launcher;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.res.Resources;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.Drawable;
import android.net.Uri;
import android.util.DisplayMetrics;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;

import java.text.Collator;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.regex.Pattern;

/**
 * Builds the launcher model (rows of tile specs) and loads tile images.
 * Pure functions, safe to call off the main thread. Every vendor intent is
 * resolved first; tiles whose target is missing are simply not created.
 */
final class AppRepo {

    static final String SELF = "com.pixaos.launcher";
    static final String KEY_FILES = "act:files";
    static final String KEY_CLASSIC = "sys:classic";
    /** Stock Newlink launcher (uid 1000); reachable from the Classic Home tile. */
    static final String STOCK_PKG = "com.newlink.overseaslauncher";

    static final class RowSpec {
        final String title;
        final ArrayList<Tile.Spec> tiles = new ArrayList<>();

        RowSpec(String title) {
            this.title = title;
        }
    }

    static final class Img {
        Bitmap bmp;
        boolean banner;
        int tint;
    }

    private static final int LAUNCH_FLAGS =
            Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED;
    /** FLAG_ACTIVITY_NO_HISTORY | NO_ANIMATION | NEW_TASK, exactly as the stock launcher. */
    private static final int SOURCE_FLAGS = 0x50010000;

    private static final String NETFLIX = "com.netflix.mediaclient";
    private static final String YOUTUBE = "com.google.android.youtube.tv";

    /** Known video apps (besides ApplicationInfo.CATEGORY_VIDEO). */
    private static final HashSet<String> VIDEO = new HashSet<>(Arrays.asList(
            NETFLIX, "com.netflix.ninja", YOUTUBE, "com.google.android.youtube.tvkids",
            "com.amazon.amazonvideo.livingroom", "com.disney.disneyplus", "in.startv.hotstar",
            "in.startv.hotstaronly", "com.jio.media.stb.ondemand", "com.jio.media.ondemand",
            "com.graymatrix.did", "com.sonyliv", "com.mxtech.videoplayer.television",
            "org.xbmc.kodi", "com.plexapp.android", "org.videolan.vlc", "com.google.android.videos",
            "tv.twitch.android.app", "com.apple.atve.androidtv.appletv", "com.hbo.hbonow",
            "com.zee5.androidtv", "com.tubitv", "com.pluto.tv", "com.mubi"));

    /** Whole package segments only: "aging" must not hide *.messaging, "test" not *.latest. */
    private static final Pattern JUNK = Pattern.compile(
            "(^|\\.)(test|testing|autotest|tvtestingtools|ijkplayerdemo|factorymenu|factory|aging|demo)($|\\.)");

    /**
     * Screen mirroring / Miracast. Opening either switches Wi-Fi into P2P/mirroring
     * mode (drops the network and ADB-over-Wi-Fi), so they only get the guarded
     * Connect tiles at the END of that row, never a second tile in Apps.
     */
    static final String CAST_PKG = "com.newlink.cast";
    static final String MIRACAST_PKG = "com.hisilicon.miracast";
    static final String KEY_CAST = "act:cast";
    static final String KEY_MIRACAST = "act:miracast";
    /** PixaCast receiver info screen (our own activity; does not touch Wi-Fi). */
    static final String KEY_PIXACAST = "act:pixacast";
    /** Never an Apps tile: mirroring (guarded Connect tile only) and the stock launcher
     *  (reachable as System > Classic Home). */
    private static final HashSet<String> NO_APP_TILE =
            new HashSet<>(Arrays.asList(CAST_PKG, MIRACAST_PKG, STOCK_PKG));

    private AppRepo() {}

    static boolean isJunk(String pkg, String label) {
        String p = pkg.toLowerCase(Locale.ROOT);
        if (JUNK.matcher(p).find()) return true;
        String l = label.toLowerCase(Locale.ROOT);
        return l.contains("factory") || l.equals("test") || l.startsWith("test ") || l.contains("autotest");
    }

    // ------------------------------------------------------------------ model

    static List<RowSpec> load(Context ctx) {
        PackageManager pm = ctx.getPackageManager();

        // Launchable apps: LEANBACK_LAUNCHER preferred, LAUNCHER fills the gaps.
        LinkedHashMap<String, ResolveInfo> byPkg = new LinkedHashMap<>();
        HashSet<String> leanback = new HashSet<>();
        for (ResolveInfo ri : query(pm, Intent.CATEGORY_LEANBACK_LAUNCHER)) {
            String p = ri.activityInfo.packageName;
            if (!byPkg.containsKey(p)) {
                byPkg.put(p, ri);
                leanback.add(p);
            }
        }
        for (ResolveInfo ri : query(pm, Intent.CATEGORY_LAUNCHER)) {
            String p = ri.activityInfo.packageName;
            if (!byPkg.containsKey(p)) byPkg.put(p, ri);
        }

        ArrayList<Tile.Spec> apps = new ArrayList<>();
        ArrayList<Tile.Spec> videos = new ArrayList<>();
        for (ResolveInfo ri : byPkg.values()) {
            ActivityInfo ai = ri.activityInfo;
            String pkg = ai.packageName;
            if (SELF.equals(pkg) || NO_APP_TILE.contains(pkg)) continue;
            String label;
            try {
                CharSequence cs = ri.loadLabel(pm);
                label = cs == null ? pkg : cs.toString().trim();
            } catch (RuntimeException e) {
                label = pkg;
            }
            if (label.isEmpty()) label = pkg;
            if (isJunk(pkg, label)) continue;
            label = tidyLabel(label);

            boolean lb = leanback.contains(pkg);
            ComponentName cn = new ComponentName(pkg, ai.name);
            Intent launch = new Intent(Intent.ACTION_MAIN)
                    .addCategory(lb ? Intent.CATEGORY_LEANBACK_LAUNCHER : Intent.CATEGORY_LAUNCHER)
                    .setComponent(cn)
                    .addFlags(LAUNCH_FLAGS);

            ApplicationInfo app = ai.applicationInfo;
            boolean isVideo = VIDEO.contains(pkg)
                    || (app != null && app.category == ApplicationInfo.CATEGORY_VIDEO);
            if (!isVideo) { // video apps live in Watch only: one tile per app
                Tile.Spec s = new Tile.Spec();
                s.key = "app:" + pkg;
                s.label = label;
                s.pkg = pkg;
                s.cn = cn;
                s.intent = launch;
                s.style = Tile.SMALL;
                apps.add(s);
            } else {
                Tile.Spec h = new Tile.Spec();
                h.key = "watch:" + pkg;
                h.label = label;
                h.pkg = pkg;
                h.cn = cn;
                h.intent = launch;
                h.style = Tile.HERO;
                if (NETFLIX.equals(pkg)) h.brand = 0xFFE50914;
                else if (YOUTUBE.equals(pkg)) h.brand = 0xFFFF0033;
                videos.add(h);
            }
        }

        final Collator col = Collator.getInstance();
        col.setStrength(Collator.PRIMARY);
        Collections.sort(apps, (a, b) -> col.compare(a.label, b.label));
        Collections.sort(videos, (a, b) -> {
            int ra = videoRank(a.pkg), rb = videoRank(b.pkg);
            return ra != rb ? ra - rb : col.compare(a.label, b.label);
        });

        RowSpec watch = new RowSpec("Watch");
        watch.tiles.addAll(videos);

        // Safe, common targets first (DOWN from the Watch row lands here);
        // the Wi-Fi-dropping mirroring tiles go last.
        RowSpec connect = new RowSpec("Connect");
        int hdmiCount = parseInt(sysprop("zysys.hdmi_count", "1"), 1);
        addAction(pm, connect, "act:hdmi1", hdmiCount > 1 ? "HDMI 1" : "HDMI", Glyphs.HDMI,
                hdmi(parseInt(sysprop("zysys.source.hdmi1", "9"), 9)));
        if (hdmiCount > 1) {
            addAction(pm, connect, "act:hdmi2", "HDMI 2", Glyphs.HDMI,
                    hdmi(parseInt(sysprop("zysys.source.hdmi2", "10"), 10)));
        }
        String filesPkg = addAction(pm, connect, KEY_FILES, "USB / Files", Glyphs.FOLDER,
                launchFor(pm, "com.newlink.filemanager"),
                action("android.settings.FILEMANAGER"),
                action("com.zhiying.FILE_MANAGER"));
        addAction(pm, connect, "act:bt", "Bluetooth", Glyphs.BLUETOOTH,
                action("android.settings.BLUETOOTH_SETTINGS"));
        // HDMI switches straight to the HDMI source; Inputs opens the source picker
        // (com.zhiying.sourceui): two different functions, so both stay.
        addAction(pm, connect, "act:inputs", "Inputs", Glyphs.INPUTS,
                action("android.settings.SOURCE"),
                action("com.android.tv.action.VIEW_INPUTS"));
        // PixaCast (laptop -> projector over the current Wi-Fi; the receiver is always on).
        addAction(pm, connect, KEY_PIXACAST, "PixaCast", Glyphs.PIXACAST,
                new Intent().setClassName(SELF, SELF + ".CastInfoActivity"));
        // ONE mirroring tile: the vendor cast hub (it offers Miracast itself), Miracast
        // only as a fallback. Both drop Wi-Fi: HomeActivity asks for a second OK.
        addAction(pm, connect, KEY_CAST, "Screen Mirroring", Glyphs.CAST,
                launchFor(pm, CAST_PKG),
                launchFor(pm, MIRACAST_PKG));

        RowSpec approw = new RowSpec("Apps");
        for (Tile.Spec s : apps) {
            // The file manager already is Connect > USB / Files.
            if (filesPkg != null && filesPkg.equals(s.pkg)) continue;
            approw.tiles.add(s);
        }

        RowSpec system = new RowSpec("System");
        addAction(pm, system, "sys:settings", "Settings", Glyphs.SETTINGS,
                action("android.settings.SETTINGS"),
                action("android.settings.MAIN_SETTING"));
        addAction(pm, system, "sys:wifi", "Wi-Fi", Glyphs.WIFI,
                action("android.settings.WIFI_SETTINGS"));
        // Bluetooth lives in Connect only (act:bt); a second identical tile here was redundant.
        addAction(pm, system, "sys:keystone", "Keystone", Glyphs.KEYSTONE,
                action("android.settings.DLP"),
                action("android.settings.PROJECTION"),
                action("android.intent.action.FOUR_POINT"));
        addAction(pm, system, "sys:picture", "Picture", Glyphs.PICTURE,
                action("android.settings.PICTURE_QUALITY_SETTING"));
        addAction(pm, system, "sys:sound", "Sound", Glyphs.SOUND,
                action("android.settings.AUDIO_QUALITY_SETTING"));
        addAction(pm, system, "sys:apps", "Manage Apps", Glyphs.APPS,
                action("android.settings.APPLICATION_SETTINGS"));
        // Escape hatch, always last: back to the stock launcher with only the remote.
        addAction(pm, system, KEY_CLASSIC, "Classic Home", Glyphs.HOME,
                new Intent(Intent.ACTION_MAIN)
                        .setComponent(new ComponentName(STOCK_PKG, STOCK_PKG + ".activity.MainActivity"))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));

        ArrayList<RowSpec> rows = new ArrayList<>(4);
        rows.add(watch);
        rows.add(connect);
        rows.add(approw);
        rows.add(system);
        return rows;
    }

    /**
     * Vendor labels such as "APP Store": an all-caps "APP"/"APPS" word becomes "App"/"Apps".
     * Real acronyms (TV, HDMI, VLC, MX) are left alone.
     */
    static String tidyLabel(String label) {
        String[] w = label.split(" ", -1);
        boolean changed = false;
        for (int i = 0; i < w.length; i++) {
            if (w[i].equals("APP") || w[i].equals("APPS")) {
                w[i] = w[i].charAt(0) + w[i].substring(1).toLowerCase(Locale.ROOT);
                changed = true;
            }
        }
        return changed ? String.join(" ", w) : label;
    }

    static String signature(List<RowSpec> rows) {
        StringBuilder sb = new StringBuilder(1024);
        for (RowSpec r : rows) {
            sb.append('#').append(r.title);
            for (Tile.Spec s : r.tiles) sb.append(';').append(s.signature());
        }
        return sb.toString();
    }

    // ------------------------------------------------------------ model cache

    private static final String CACHE_MAGIC = "pixa-model 2";

    /**
     * Persists the model so a cold start (common after LMK on 1 GB RAM) can paint
     * immediately while the real {@link #load} runs in the background.
     */
    static void writeCache(File f, List<RowSpec> rows) {
        StringBuilder sb = new StringBuilder(4096);
        sb.append(CACHE_MAGIC).append('\n');
        for (RowSpec r : rows) {
            sb.append("R\t").append(enc(r.title)).append('\n');
            for (Tile.Spec s : r.tiles) {
                sb.append("T\t").append(enc(s.key))
                        .append('\t').append(enc(s.label))
                        .append('\t').append(s.style)
                        .append('\t').append(s.glyph)
                        .append('\t').append(enc(s.pkg))
                        .append('\t').append(enc(s.cn == null ? null : s.cn.flattenToString()))
                        .append('\t').append(s.brand)
                        .append('\t').append(enc(s.intent == null ? null : s.intent.toUri(Intent.URI_INTENT_SCHEME)))
                        .append('\n');
            }
        }
        File tmp = new File(f.getPath() + ".tmp");
        try (FileOutputStream out = new FileOutputStream(tmp)) {
            out.write(sb.toString().getBytes(StandardCharsets.UTF_8));
            out.getFD().sync();
        } catch (IOException | RuntimeException e) {
            tmp.delete();
            return;
        }
        if (!tmp.renameTo(f)) tmp.delete();
    }

    /** @return the cached model, or null if it is missing or unreadable. */
    static List<RowSpec> readCache(File f) {
        if (!f.isFile() || f.length() > 256 * 1024) return null;
        try {
            byte[] b = new byte[(int) f.length()];
            try (FileInputStream in = new FileInputStream(f)) {
                int n = 0;
                while (n < b.length) {
                    int k = in.read(b, n, b.length - n);
                    if (k < 0) return null;
                    n += k;
                }
            }
            String[] lines = new String(b, StandardCharsets.UTF_8).split("\n");
            if (lines.length == 0 || !CACHE_MAGIC.equals(lines[0])) return null;
            ArrayList<RowSpec> rows = new ArrayList<>(4);
            RowSpec cur = null;
            for (int i = 1; i < lines.length; i++) {
                String[] p = lines[i].split("\t", -1);
                if (p.length == 2 && "R".equals(p[0])) {
                    cur = new RowSpec(dec(p[1]));
                    rows.add(cur);
                } else if (p.length == 9 && "T".equals(p[0]) && cur != null) {
                    Tile.Spec s = new Tile.Spec();
                    s.key = dec(p[1]);
                    s.label = dec(p[2]);
                    s.style = Integer.parseInt(p[3]);
                    s.glyph = Integer.parseInt(p[4]);
                    s.pkg = dec(p[5]);
                    String cn = dec(p[6]);
                    s.cn = cn == null ? null : ComponentName.unflattenFromString(cn);
                    s.brand = Integer.parseInt(p[7]);
                    String uri = dec(p[8]);
                    if (s.key == null || s.label == null || uri == null) return null;
                    s.intent = Intent.parseUri(uri, Intent.URI_INTENT_SCHEME);
                    cur.tiles.add(s);
                } else if (!lines[i].isEmpty()) {
                    return null;
                }
            }
            return rows.isEmpty() ? null : rows;
        } catch (Exception e) {
            return null;
        }
    }

    private static String enc(String s) {
        return s == null ? "" : Uri.encode(s);
    }

    private static String dec(String s) {
        return s == null || s.isEmpty() ? null : Uri.decode(s);
    }

    private static int videoRank(String pkg) {
        if (NETFLIX.equals(pkg)) return 0;
        if (YOUTUBE.equals(pkg)) return 1;
        return 2;
    }

    private static List<ResolveInfo> query(PackageManager pm, String category) {
        try {
            Intent i = new Intent(Intent.ACTION_MAIN).addCategory(category);
            List<ResolveInfo> l = pm.queryIntentActivities(i, 0);
            return l == null ? Collections.<ResolveInfo>emptyList() : l;
        } catch (RuntimeException e) {
            return Collections.emptyList();
        }
    }

    private static Intent action(String a) {
        return new Intent(a).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
    }

    private static Intent launchFor(PackageManager pm, String pkg) {
        Intent i = null;
        try {
            i = pm.getLeanbackLaunchIntentForPackage(pkg);
            if (i == null) i = pm.getLaunchIntentForPackage(pkg);
        } catch (RuntimeException ignored) {
        }
        if (i != null) i.addFlags(LAUNCH_FLAGS);
        return i;
    }

    private static Intent hdmi(int sourceId) {
        return new Intent()
                .setComponent(new ComponentName("com.newlink.nlsource", "com.newlink.nlsource.MainActivity"))
                .putExtra("SourceName", sourceId)
                .addFlags(SOURCE_FLAGS);
    }

    /**
     * Adds the tile using the first candidate intent that resolves; none = no tile.
     * @return the package that handles it, or null if no tile was added
     */
    private static String addAction(PackageManager pm, RowSpec row, String key, String label,
                                    int glyph, Intent... candidates) {
        for (Intent i : candidates) {
            if (i == null) continue;
            ResolveInfo ri;
            try {
                ri = pm.resolveActivity(i, PackageManager.MATCH_DEFAULT_ONLY);
            } catch (RuntimeException e) {
                ri = null;
            }
            if (ri == null || ri.activityInfo == null) continue;
            if ("android".equals(ri.activityInfo.packageName)) continue; // ResolverActivity chooser
            Tile.Spec s = new Tile.Spec();
            s.key = key;
            s.label = label;
            s.glyph = glyph;
            s.intent = i;
            s.style = Tile.SMALL;
            row.tiles.add(s);
            return ri.activityInfo.packageName;
        }
        return null;
    }

    static String sysprop(String key, String def) {
        try {
            Class<?> c = Class.forName("android.os.SystemProperties");
            Object v = c.getMethod("get", String.class, String.class).invoke(null, key, def);
            String s = v == null ? def : v.toString();
            return s.isEmpty() ? def : s;
        } catch (Throwable t) {
            return def;
        }
    }

    private static int parseInt(String s, int def) {
        try {
            return Integer.parseInt(s.trim());
        } catch (RuntimeException e) {
            return def;
        }
    }

    // ----------------------------------------------------------------- images

    /**
     * Loads a banner (scaled to the card) or a crisp high-density icon. Runs on
     * the single background executor; returns null if nothing could be loaded.
     */
    static Img loadImage(PackageManager pm, Tile.Spec s, int cardW, int cardH, int iconPx) {
        if (s.cn == null) return null;
        Img out = new Img();
        // Icon first: every card keeps the same dark, tinted card language (light-grey
        // banners clashed with it and hid the focus ring). Banner only as a fallback.
        Drawable icon = hiResIcon(pm, s.cn);
        if (icon != null) {
            out.bmp = render(icon, iconPx, iconPx);
            if (out.bmp != null) {
                out.tint = dominantColor(out.bmp);
                return out;
            }
        }
        Drawable banner = hiResBanner(pm, s.cn);
        if (banner == null) {
            try {
                banner = pm.getActivityBanner(s.cn);
            } catch (Throwable ignored) {
            }
        }
        if (banner == null) {
            try {
                banner = pm.getApplicationBanner(s.pkg);
            } catch (Throwable ignored) {
            }
        }
        if (banner == null) return null;
        out.bmp = render(banner, Math.round(cardH * 16f / 9f), cardH); // keep the 16:9 art undistorted
        if (out.bmp == null) return null;
        out.banner = true;
        return out;
    }

    /**
     * Banner decoded at xhdpi regardless of the 160 dpi screen: a banner shipped only in
     * drawable-xhdpi (the documented 320x180 asset) would otherwise decode at 160x90 and
     * be upscaled into the card.
     */
    private static Drawable hiResBanner(PackageManager pm, ComponentName cn) {
        try {
            ActivityInfo ai = pm.getActivityInfo(cn, 0);
            int res = ai.banner != 0 ? ai.banner : (ai.applicationInfo == null ? 0 : ai.applicationInfo.banner);
            if (res == 0) return null;
            Resources r = pm.getResourcesForApplication(ai.applicationInfo);
            return r.getDrawableForDensity(res, DisplayMetrics.DENSITY_XHIGH, null);
        } catch (Throwable t) {
            return null;
        }
    }

    private static Drawable hiResIcon(PackageManager pm, ComponentName cn) {
        try {
            ActivityInfo ai = pm.getActivityInfo(cn, 0);
            int res = ai.getIconResource();
            if (res != 0) {
                Resources r = pm.getResourcesForApplication(ai.applicationInfo);
                Drawable dr = r.getDrawableForDensity(res, DisplayMetrics.DENSITY_XXHIGH, null);
                if (dr != null) return dr;
            }
        } catch (Throwable ignored) {
        }
        try {
            return pm.getActivityIcon(cn);
        } catch (Throwable t) {
            return null;
        }
    }

    private static Bitmap render(Drawable d, int w, int h) {
        if (w <= 0 || h <= 0) return null;
        try {
            Bitmap b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
            Canvas c = new Canvas(b);
            d.setBounds(0, 0, w, h);
            d.draw(c);
            c.setBitmap(null);
            return b;
        } catch (Throwable t) {
            return null;
        }
    }

    /** Chroma-weighted average colour: picks the brand hue rather than grey. */
    static int dominantColor(Bitmap b) {
        int w = b.getWidth(), h = b.getHeight();
        int[] px = new int[w * h];
        b.getPixels(px, 0, w, 0, 0, w, h);
        long rs = 0, gs = 0, bs = 0, ws = 0;
        for (int i = 0; i < px.length; i += 2) {
            int p = px[i];
            if ((p >>> 24) < 128) continue;
            int r = (p >> 16) & 0xFF, g = (p >> 8) & 0xFF, bl = p & 0xFF;
            int mx = Math.max(r, Math.max(g, bl)), mn = Math.min(r, Math.min(g, bl));
            int wt = 4 + (mx - mn);
            rs += (long) r * wt;
            gs += (long) g * wt;
            bs += (long) bl * wt;
            ws += wt;
        }
        if (ws == 0) return 0;
        return Color.rgb((int) (rs / ws), (int) (gs / ws), (int) (bs / ws));
    }
}
