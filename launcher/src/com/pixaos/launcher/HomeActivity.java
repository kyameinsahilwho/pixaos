package com.pixaos.launcher;

import android.app.Activity;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothManager;
import android.content.ActivityNotFoundException;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.RadialGradient;
import android.graphics.Rect;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.graphics.drawable.BitmapDrawable;
import android.graphics.drawable.ColorDrawable;
import android.util.DisplayMetrics;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.os.SystemClock;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.provider.Settings;
import android.text.format.DateFormat;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextClock;
import android.widget.TextView;
import android.widget.Toast;

import java.io.File;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * PixaOS home screen. UI is built in code; D-pad navigation is handled here
 * and delegated to {@link FocusGrid} (FocusFinder is never used).
 */
public final class HomeActivity extends Activity implements Tile.Host {

    private static final long REPEAT_GAP_MS = 90;
    private static final long HOME_AGAIN_WINDOW_MS = 2500;
    /** A focus change this soon after a touch/mouse event is the user's, not the framework's. */
    private static final long POINTER_GRACE_MS = 500;
    /** Mirroring tiles need a second OK within this window (they drop Wi-Fi). */
    private static final long CONFIRM_WINDOW_MS = 2000;
    private static final String PREFS = "ui";

    // Layout, in dp (1 dp == 1 px on this 160 dpi projector).
    private static final int SAFE_X = 64;      // ~5% horizontal overscan
    private static final int SAFE_TOP = 36;    // 5% vertical overscan
    private static final int SAFE_BOTTOM = 36;
    /** Hero cards share the row width when there are few of them (no empty right side). */
    private static final int HERO_H = 160, HERO_GAP = 28, HERO_ICON = 92;
    private static final int SMALL_W = 208, SMALL_H = 116, SMALL_GAP = 28, SMALL_ICON = 52;
    /** Flat colour of the background's lower part: the bottom fade blends into exactly this. */
    private static final int BG_BOTTOM = 0xFF05080F;
    private static final int BG_SOLID = 0xFF0A1222;

    private final Handler main = new Handler(Looper.getMainLooper());
    private final HashMap<String, AppRepo.Img> cache = new HashMap<>();
    private final HashSet<String> evict = new HashSet<>();
    /** Image cache keys whose decode is queued or running (no duplicate work). */
    private final HashSet<String> inFlight = new HashSet<>();
    private ExecutorService io;

    private float d;
    private int bgMode = 1, scrimMode = 1;
    private SharedPreferences prefs;
    private FocusGrid grid;
    private ScrollView page;
    private LinearLayout content;
    private TextClock ampm;
    private GlyphView netIcon, btIcon;
    private TextView netText;

    private List<AppRepo.RowSpec> model;
    private String modelSig;          // null until the first model has been applied
    private File modelFile;
    private volatile String writtenSig; // signature of the model in modelFile (io thread)
    /** Bumped whenever pending image results must be discarded (trim, evict, density). */
    private int imageEpoch;
    private boolean imagesDropped;

    // Focus restored after the process was killed (stateNotNeeded: no saved state).
    private boolean restorePending;
    private String restoreKey, restoreRowName;
    private int restoreRow, restoreCol;

    private long lastPointerAt = Long.MIN_VALUE / 2;
    private String armedKey;
    private long armedAt;

    private long lastMoveAt;
    private boolean centerDown, centerLong;
    private boolean resumed, launched;
    private long pausedAt;
    private boolean netRegistered;
    private Configuration lastConfig;

    // ------------------------------------------------------------ lifecycle

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        io = Executors.newSingleThreadExecutor(r -> {
            Thread t = new Thread(() -> {
                Process.setThreadPriority(Process.THREAD_PRIORITY_BACKGROUND);
                r.run();
            }, "pixa-io");
            t.setDaemon(true);
            return t;
        });
        lastConfig = new Configuration(getResources().getConfiguration());
        modelFile = new File(getFilesDir(), "model.txt");
        // A/B switches for on-device measurements (adb shell setprop debug.pixa.* ; force-stop).
        bgMode = parseIntSafe(AppRepo.sysprop("debug.pixa.bg", "1"), 1);
        scrimMode = parseIntSafe(AppRepo.sysprop("debug.pixa.scrim", "0"), 0);
        Tile.hwBitmaps = parseIntSafe(AppRepo.sysprop("debug.pixa.hw", "1"), 1) == 1;
        Tile.glow = parseIntSafe(AppRepo.sysprop("debug.pixa.glow", "1"), 1) == 1;
        Tile.opaqueFaces = parseIntSafe(AppRepo.sysprop("debug.pixa.f565", "0"), 0) == 1;
        purgeEnabled = parseIntSafe(AppRepo.sysprop("debug.pixa.purge", "1"), 1) == 1;

        SharedPreferences p = getSharedPreferences(PREFS, MODE_PRIVATE);
        prefs = p;
        if (p.contains("k") || p.contains("rn")) {
            restorePending = true;
            restoreKey = p.getString("k", null);
            restoreRowName = p.getString("rn", null);
            restoreRow = p.getInt("r", 0);
            restoreCol = p.getInt("c", 0);
        }
        buildUi(); // after reading the saved focus: building focuses the first tile and saves it
        // Cold start (frequent after LMK): paint the last known model at once and do the
        // slow PackageManager scan on the io thread; it is applied only if it differs.
        List<AppRepo.RowSpec> cached = AppRepo.readCache(modelFile);
        if (cached != null) {
            model = cached;
            modelSig = AppRepo.signature(cached);
            writtenSig = modelSig;
            applyModel(false);
            restoreFocus();
        }
        refresh.run();

        IntentFilter pf = new IntentFilter();
        pf.addAction(Intent.ACTION_PACKAGE_ADDED);
        pf.addAction(Intent.ACTION_PACKAGE_REMOVED);
        pf.addAction(Intent.ACTION_PACKAGE_CHANGED);
        pf.addAction(Intent.ACTION_PACKAGE_REPLACED);
        pf.addDataScheme("package");
        registerReceiver(packageReceiver, pf);

        IntentFilter mf = new IntentFilter();
        mf.addAction(Intent.ACTION_MEDIA_MOUNTED);
        mf.addAction(Intent.ACTION_MEDIA_UNMOUNTED);
        mf.addAction(Intent.ACTION_MEDIA_REMOVED);
        mf.addAction(Intent.ACTION_MEDIA_BAD_REMOVAL);
        mf.addAction(Intent.ACTION_MEDIA_EJECT);
        mf.addDataScheme("file");
        registerReceiver(mediaReceiver, mf);

        IntentFilter bf = new IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED);
        bf.addAction(BluetoothAdapter.ACTION_CONNECTION_STATE_CHANGED);
        bf.addAction(android.bluetooth.BluetoothDevice.ACTION_ACL_CONNECTED);
        bf.addAction(android.bluetooth.BluetoothDevice.ACTION_ACL_DISCONNECTED);
        registerReceiver(btReceiver, bf);
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (imagesDropped) {
            imagesDropped = false;
            loadImages();
        }
        startNetwork();
        updateUsbBadge();
        CastService.ensureRunning(this); // PixaCast listener (foreground service, same process)
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
        launched = false;
        centerDown = false;
        if (ampm != null) ampm.setVisibility(DateFormat.is24HourFormat(this) ? View.GONE : View.VISIBLE);
        updateBt();
        if (grid != null) grid.reassert();
    }

    @Override
    protected void onPause() {
        super.onPause();
        resumed = false;
        pausedAt = SystemClock.uptimeMillis();
        centerDown = false;
        armedKey = null;
        saveFocus();
    }

    /**
     * The process is often LMK-killed while a video app plays: the focus is persisted on
     * every model focus change (apply() = in-memory commit + async write), not only here.
     */
    private void saveFocus() {
        String key = grid == null ? null : grid.currentKey();
        if (key == null || prefs == null) return;
        prefs.edit()
                .putString("k", key)
                .putString("rn", grid.currentRowName())
                .putInt("r", grid.currentRow())
                .putInt("c", grid.currentCol())
                .apply();
    }

    private static int parseIntSafe(String s, int def) {
        try {
            return Integer.parseInt(s.trim());
        } catch (RuntimeException e) {
            return def;
        }
    }

    @Override
    protected void onStop() {
        super.onStop();
        stopNetwork();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        safeUnregister(packageReceiver);
        safeUnregister(mediaReceiver);
        safeUnregister(btReceiver);
        stopNetwork();
        main.removeCallbacksAndMessages(null);
        io.shutdownNow();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        // HOME pressed while we were already the home screen -> go back to the start.
        // Coming back from an app we launched -> keep the remembered focus.
        boolean homeAgain = resumed
                || (!launched && SystemClock.uptimeMillis() - pausedAt < HOME_AGAIN_WINDOW_MS);
        if (homeAgain && grid != null) grid.reset(resumed);
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus && grid != null) grid.reassert();
    }

    @Override
    public void onConfigurationChanged(Configuration nc) {
        super.onConfigurationChanged(nc);
        int diff = lastConfig.diff(nc);
        lastConfig = new Configuration(nc);
        int rebuild = ActivityInfo.CONFIG_LOCALE | ActivityInfo.CONFIG_DENSITY
                | ActivityInfo.CONFIG_FONT_SCALE | ActivityInfo.CONFIG_SCREEN_SIZE
                | ActivityInfo.CONFIG_SMALLEST_SCREEN_SIZE | ActivityInfo.CONFIG_LAYOUT_DIRECTION;
        if ((diff & rebuild) == 0) return;
        String key = grid.currentKey();
        String rowName = grid.currentRowName();
        int r = grid.currentRow(), c = grid.currentCol();
        if ((diff & ActivityInfo.CONFIG_DENSITY) != 0) {
            Tile.clearShared();
            cache.clear();
            inFlight.clear();
            imageEpoch++;
        }
        buildUi();
        if (model != null) {
            applyModel(false);
            grid.focusKey(key, rowName, r, c, false);
        }
        refresh.run(); // labels may be localised differently: reload off the main thread

        // The status views were just recreated in their default state; fill them now.
        ConnectivityManager cm = getSystemService(ConnectivityManager.class);
        if (cm != null) {
            try {
                showNet(cm.getNetworkCapabilities(cm.getActiveNetwork()));
            } catch (RuntimeException ignored) {
            }
        }
        updateBt();
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        // BACKGROUND arrives after nearly every Netflix/YouTube session; the images are
        // < 1.2 MB in total, so only give them up when the process is about to go.
        if (level >= TRIM_MEMORY_COMPLETE) {
            cache.clear();
            inFlight.clear();
            imageEpoch++; // decodes still running must not refill the cache
            Tile.clearShared();
            if (grid != null) {
                for (FocusGrid.Row row : grid.rows()) {
                    for (Tile t : row.tiles) {
                        if (t.hasImage()) t.setImage(null, false);
                        else t.dropFace();
                    }
                }
            }
            imagesDropped = true;
        }
    }

    @Override
    public void onBackPressed() {
        // Home has nowhere to go back to.
    }

    // ---------------------------------------------------------------- input

    @Override
    public boolean dispatchTouchEvent(MotionEvent ev) {
        lastPointerAt = SystemClock.uptimeMillis();
        return super.dispatchTouchEvent(ev);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent ev) {
        if (ev.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) lastPointerAt = SystemClock.uptimeMillis();
        return super.dispatchGenericMotionEvent(ev);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        final int code = e.getKeyCode();
        final boolean down = e.getAction() == KeyEvent.ACTION_DOWN;
        switch (code) {
            case KeyEvent.KEYCODE_DPAD_LEFT:
            case KeyEvent.KEYCODE_DPAD_RIGHT:
            case KeyEvent.KEYCODE_DPAD_UP:
            case KeyEvent.KEYCODE_DPAD_DOWN:
                if (down && grid != null && grid.rowCount() > 0) { // nothing to move until the model is in
                    long now = SystemClock.uptimeMillis();
                    // Held key: one step per REPEAT_GAP_MS, never a burst of skipped tiles.
                    if (e.getRepeatCount() > 0 && now - lastMoveAt < REPEAT_GAP_MS) return true;
                    lastMoveAt = now;
                    centerDown = false;
                    armedKey = null;
                    if (code == KeyEvent.KEYCODE_DPAD_LEFT) grid.moveH(-1);
                    else if (code == KeyEvent.KEYCODE_DPAD_RIGHT) grid.moveH(1);
                    else if (code == KeyEvent.KEYCODE_DPAD_UP) grid.moveV(-1);
                    else grid.moveV(1);
                }
                return true;
            case KeyEvent.KEYCODE_DPAD_CENTER:
            case KeyEvent.KEYCODE_ENTER:
            case KeyEvent.KEYCODE_NUMPAD_ENTER:
            case KeyEvent.KEYCODE_BUTTON_A:
                handleSelect(e);
                return true;
            case KeyEvent.KEYCODE_MENU:
                if (down && e.getRepeatCount() == 0 && grid != null) showAppInfo(grid.current());
                return true;
            case KeyEvent.KEYCODE_BACK:
                return true; // consume both down and up: BACK on home does nothing
            default:
                return super.dispatchKeyEvent(e);
        }
    }

    private void handleSelect(KeyEvent e) {
        Tile t = grid == null ? null : grid.current();
        if (e.getAction() == KeyEvent.ACTION_DOWN) {
            if (e.getRepeatCount() == 0) {
                centerDown = true;
                centerLong = false;
            } else if (centerDown && !centerLong && t != null && t.isApp()
                    && e.getEventTime() - e.getDownTime() >= ViewConfiguration.getLongPressTimeout()) {
                centerLong = true;
                showAppInfo(t);
            }
        } else if (e.getAction() == KeyEvent.ACTION_UP) {
            boolean fire = centerDown && !centerLong && !e.isCanceled();
            centerDown = false;
            if (fire && t != null) launch(t);
        }
    }

    @Override
    public void onTileFocused(Tile t) {
        if (grid == null) return;
        Tile cur = grid.current();
        // Leaving touch mode, the framework's restoreDefaultFocus() focuses the first tile and
        // eats the key; without a recent pointer event that is not the user's choice, so keep
        // the model's position and push view focus back to it.
        if (cur != null && cur != t && SystemClock.uptimeMillis() - lastPointerAt > POINTER_GRACE_MS) {
            grid.reassert();
            return;
        }
        grid.syncTo(t);
    }

    @Override
    public void onTileClicked(Tile t) {
        // Touch / mouse only; remote keys never reach the view (consumed above).
        if (grid != null) grid.syncTo(t);
        launch(t);
    }

    // ------------------------------------------------------------- launching

    private static boolean dropsWifi(Tile t) {
        return AppRepo.KEY_CAST.equals(t.spec.key) || AppRepo.KEY_MIRACAST.equals(t.spec.key);
    }

    /**
     * Screen Mirroring: ask which kind of device is casting, like the stock launcher's hub did
     * (that hub activity is private to the stock launcher). Android / Windows -> Miracast
     * (com.hisilicon.miracast), iPhone / iPad / Mac -> AirPlay (com.newlink.cast).
     */
    private void showMirrorChooser(Tile t) {
        final String[] pkgs = {AppRepo.MIRACAST_PKG, AppRepo.CAST_PKG};
        final String[] labels = {
                "Android phone, Windows laptop  •  Miracast",
                "iPhone, iPad, Mac  •  AirPlay",
        };
        android.app.AlertDialog d = new android.app.AlertDialog.Builder(this,
                android.R.style.Theme_DeviceDefault_Dialog_Alert)
                .setTitle("Screen Mirroring — what are you casting from?")
                .setItems(labels, (dlg, which) -> {
                    dlg.dismiss();
                    t.pulse();
                    Intent i = null;
                    try {
                        PackageManager pm = getPackageManager();
                        i = pm.getLeanbackLaunchIntentForPackage(pkgs[which]);
                        if (i == null) i = pm.getLaunchIntentForPackage(pkgs[which]);
                    } catch (RuntimeException ignored) {
                    }
                    if (i == null) {
                        toast(labels[which] + " is not installed");
                        return;
                    }
                    i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
                    if (!start(i)) toast("Could not open " + labels[which]);
                })
                .setNegativeButton("Cancel", null)
                .create();
        d.show();
        if (d.getListView() != null) {
            d.getListView().setSelection(0);
            d.getListView().requestFocus();
        }
    }

    private void launch(Tile t) {
        if (dropsWifi(t)) {
            // The chooser itself is the confirmation step (both options switch Wi-Fi to mirroring).
            showMirrorChooser(t);
            return;
        }
        t.pulse();
        if (start(new Intent(t.spec.intent))) {
            // Escape hatch to the stock launcher: the next HOME must not land on it again
            // (one stray OK would bounce straight back), so start over from the first tile.
            if (AppRepo.KEY_CLASSIC.equals(t.spec.key) && grid != null) grid.reset(false);
            return;
        }
        if (t.spec.pkg != null) {
            Intent f = null;
            try {
                f = getPackageManager().getLeanbackLaunchIntentForPackage(t.spec.pkg);
                if (f == null) f = getPackageManager().getLaunchIntentForPackage(t.spec.pkg);
            } catch (RuntimeException ignored) {
            }
            if (f != null) {
                f.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
                if (start(f)) return;
            }
            scheduleRefresh(); // the app may have just gone away
        }
        toast("Can't open " + t.spec.label);
    }

    private void showAppInfo(Tile t) {
        if (t == null || !t.isApp()) return;
        Intent i = new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.fromParts("package", t.spec.pkg, null)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        if (start(i)) return;
        if (start(new Intent("android.settings.APPLICATION_SETTINGS").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))) {
            toast(t.spec.label + ": choose it in the list");
            return;
        }
        toast("App info isn't available");
    }

    private boolean start(Intent i) {
        try {
            startActivity(i);
            launched = true;
            return true;
        } catch (ActivityNotFoundException | SecurityException e) {
            return false;
        } catch (RuntimeException e) {
            return false;
        }
    }

    private void toast(String s) {
        Toast.makeText(this, s, Toast.LENGTH_SHORT).show();
    }

    // ------------------------------------------------------------------- UI

    private int dp(float v) {
        return Math.round(v * d);
    }

    private void buildUi() {
        d = getResources().getDisplayMetrics().density;
        applyWindowBackground();

        FrameLayout root = new FrameLayout(this); // no background: the window bg is drawn once
        LinearLayout column = new LinearLayout(this);
        column.setOrientation(LinearLayout.VERTICAL);
        root.addView(column, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        column.addView(buildTopBar(), new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        page = new PageScroll(this);
        page.setVerticalScrollBarEnabled(false);
        page.setOverScrollMode(View.OVER_SCROLL_NEVER);
        page.setClipToPadding(false);
        page.setPadding(0, 0, 0, dp(SAFE_BOTTOM));
        page.setFocusable(false);
        content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setClipChildren(false); // focus glow may spill into the neighbouring row's margin
        // Room below the last row, so every row top is a reachable scroll offset
        // (FocusGrid rests the page on whole rows only).
        content.setPadding(0, 0, 0, getResources().getDisplayMetrics().heightPixels);
        page.addView(content, new ScrollView.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        column.addView(page, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        // Bottom fade over the peek of the next row, inside the bottom safe band only (a
        // focused last-row card ends above it). A 1 px wide pre-rendered alpha ramp,
        // stretched: no gradient shader, no dithering, no saveLayer per frame.
        if (scrimMode != 0) {
            View scrim = new FadeView(this, bgMode == 0 ? BG_SOLID : BG_BOTTOM, dp(44));
            root.addView(scrim, new FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, dp(44), Gravity.BOTTOM));
        }

        setContentView(root);
        grid = new FocusGrid(page, d);
        grid.setListener(g -> saveFocus());
    }

    /**
     * The window background is drawn every frame (HWUI has no partial updates here), so it
     * must be cheap: one opaque bitmap at quarter resolution (230 KB instead of 3.7 MB),
     * filtered up; the content is only very soft gradients, so bilinear upscaling loses
     * nothing visible. bgMode 0 = flat colour, 2 = full resolution, 3 = half resolution.
     */
    private void applyWindowBackground() {
        if (bgMode == 0) {
            getWindow().setBackgroundDrawable(new ColorDrawable(BG_SOLID));
            return;
        }
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int div = bgMode == 2 ? 1 : (bgMode == 3 ? 2 : 4);
        int w = Math.max(16, dm.widthPixels / div), h = Math.max(16, dm.heightPixels / div);
        Bitmap b;
        try {
            b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
        } catch (Throwable t) {
            getWindow().setBackgroundDrawable(new ColorDrawable(BG_SOLID));
            return;
        }
        Canvas c = new Canvas(b);
        Paint p = new Paint(Paint.DITHER_FLAG);
        p.setShader(new LinearGradient(0, 0, 0, h,
                new int[]{0xFF16284C, 0xFF0C172C, 0xFF070C18, BG_BOTTOM},
                new float[]{0f, 0.36f, 0.70f, 0.86f}, Shader.TileMode.CLAMP));
        c.drawRect(0, 0, w, h, p);
        // Ambient light from the top right, behind the status area.
        p.setShader(new RadialGradient(w * 0.86f, -h * 0.12f, w * 0.62f,
                new int[]{0x302F9BFF, 0x0A2F9BFF, 0x002F9BFF}, new float[]{0f, 0.55f, 1f},
                Shader.TileMode.CLAMP));
        c.drawRect(0, 0, w, h, p);
        // And a faint violet counter-light bottom left.
        p.setShader(new RadialGradient(w * 0.05f, h * 1.05f, w * 0.45f,
                new int[]{0x147B5CFF, 0x007B5CFF}, null, Shader.TileMode.CLAMP));
        c.drawRect(0, 0, w, h, p);
        c.setBitmap(null);
        BitmapDrawable bd = new BitmapDrawable(getResources(), b);
        bd.setFilterBitmap(true);
        bd.setDither(false);
        getWindow().setBackgroundDrawable(bd);
    }

    private View buildTopBar() {
        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setPadding(dp(SAFE_X), dp(SAFE_TOP), dp(SAFE_X), dp(6));

        // One line: big clock, am/pm, then the date on the same baseline. Saves a text
        // line of height so Watch, Connect and Apps all fit on the first screen.
        LinearLayout timeRow = new LinearLayout(this);
        timeRow.setOrientation(LinearLayout.HORIZONTAL);
        timeRow.setBaselineAligned(true);
        TextClock clock = new TextClock(this);
        clock.setFormat12Hour("h:mm");
        clock.setFormat24Hour("HH:mm");
        clock.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 50);
        clock.setTypeface(Typeface.create("sans-serif-light", Typeface.NORMAL));
        clock.setTextColor(0xFFFFFFFF);
        clock.setIncludeFontPadding(false);
        timeRow.addView(clock);

        ampm = new TextClock(this);
        ampm.setFormat12Hour("a");
        ampm.setFormat24Hour("a");
        ampm.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 20);
        ampm.setTextColor(0xFFC6D2E4);
        ampm.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        ampm.setIncludeFontPadding(false);
        LinearLayout.LayoutParams alp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        alp.leftMargin = dp(8);
        timeRow.addView(ampm, alp);
        ampm.setVisibility(DateFormat.is24HourFormat(this) ? View.GONE : View.VISIBLE);

        View rule = new View(this);
        rule.setBackgroundColor(0x40C6D2E4);
        LinearLayout.LayoutParams rulp = new LinearLayout.LayoutParams(dp(2), dp(26));
        rulp.leftMargin = dp(20);
        rulp.rightMargin = dp(18);
        rulp.gravity = Gravity.CENTER_VERTICAL;
        timeRow.addView(rule, rulp);

        TextClock date = new TextClock(this);
        String pattern = DateFormat.getBestDateTimePattern(Locale.getDefault(), "EEEEdMMMM");
        date.setFormat12Hour(pattern);
        date.setFormat24Hour(pattern);
        date.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 21);
        date.setTextColor(0xFFC6D2E4);
        date.setIncludeFontPadding(false);
        timeRow.addView(date);
        bar.addView(timeRow);

        View spacer = new View(this);
        bar.addView(spacer, new LinearLayout.LayoutParams(0, 1, 1f));

        netIcon = new GlyphView(this, Glyphs.WIFI_OFF);
        bar.addView(netIcon, new LinearLayout.LayoutParams(dp(30), dp(30)));
        netText = statusText();
        netText.setText("Offline");
        bar.addView(netText, gapLp(8));

        btIcon = new GlyphView(this, Glyphs.BLUETOOTH);
        btIcon.setVisibility(View.GONE);
        LinearLayout.LayoutParams blp = new LinearLayout.LayoutParams(dp(28), dp(28));
        blp.leftMargin = dp(26);
        bar.addView(btIcon, blp);

        return bar;
    }

    private TextView statusText() {
        TextView t = new TextView(this);
        t.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 19);
        t.setTextColor(0xFFE2EAF5);
        t.setSingleLine(true);
        return t;
    }

    private LinearLayout.LayoutParams gapLp(int left) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        lp.leftMargin = dp(left);
        return lp;
    }

    private FocusGrid.Row buildRow(AppRepo.RowSpec spec) {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setClipChildren(false);

        TextView title = new TextView(this);
        title.setText(spec.title);
        title.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 23);
        title.setTypeface(Typeface.create("sans-serif", Typeface.BOLD));
        title.setLetterSpacing(0.02f);
        title.setIncludeFontPadding(false);
        title.setPadding(dp(SAFE_X + 2), dp(8), dp(SAFE_X), 0);
        box.addView(title);

        HorizontalScrollView hsv = new RowScroll(this, dp(SAFE_X - SMALL_GAP));
        hsv.setHorizontalScrollBarEnabled(false);
        hsv.setOverScrollMode(View.OVER_SCROLL_NEVER);
        hsv.setFocusable(false);
        hsv.setClipChildren(false);   // let the 1.08x focused card grow into the padding
        hsv.setClipToPadding(false);  // rows bleed to the screen edge while scrolling
        hsv.setPadding(dp(SAFE_X), dp(14), dp(SAFE_X), dp(14));

        Strip strip = new Strip(this);
        strip.setOrientation(LinearLayout.HORIZONTAL);
        // The tiles' real parent: without this its RenderNode clips the scaled card and the
        // focus stroke to the one-tile-tall strip; the overflow lands in the hsv padding.
        strip.setClipChildren(false);
        strip.setClipToPadding(false);
        hsv.addView(strip, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        box.addView(hsv, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        FocusGrid.Row row = new FocusGrid.Row(spec.title, box, title, hsv, strip);
        int heroes = 0;
        for (Tile.Spec s : spec.tiles) if (s.style == Tile.HERO) heroes++;
        int heroW = heroWidth(heroes);
        int smallW = smallWidth(spec.tiles.size() - heroes);
        for (int i = 0; i < spec.tiles.size(); i++) {
            Tile.Spec s = spec.tiles.get(i);
            boolean hero = s.style == Tile.HERO;
            Tile t = new Tile(this, s, this);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    hero ? heroW : smallW, dp(hero ? HERO_H : SMALL_H));
            if (i > 0) lp.leftMargin = dp(hero ? HERO_GAP : SMALL_GAP);
            strip.addView(t, lp);
            row.tiles.add(t);
        }
        return row;
    }

    /**
     * Up to three hero cards split the safe width between them; more scroll at the
     * three-up width, so a scrolled row always shows exactly three whole cards.
     */
    private int heroWidth(int n) {
        int avail = getResources().getDisplayMetrics().widthPixels - 2 * dp(SAFE_X);
        int k = n <= 0 || n > 3 ? 3 : n;
        return (avail - (k - 1) * dp(HERO_GAP)) / k;
    }

    /**
     * Five small cards fill the safe width exactly. A row with fewer cards (Apps with only
     * a few installed) spreads them over the width as wide cards instead of leaving half
     * the band empty; two is the widest (a single card stays half width).
     */
    private int smallWidth(int n) {
        int avail = getResources().getDisplayMetrics().widthPixels - 2 * dp(SAFE_X);
        if (n >= 5 || n <= 0) return dp(SMALL_W);
        int k = Math.max(2, n);
        return (avail - (k - 1) * dp(SMALL_GAP)) / k;
    }

    /** (Re)creates all rows from {@link #model}; caller restores focus if needed. */
    private void applyModel(boolean keepFocus) {
        String key = keepFocus ? grid.currentKey() : null;
        String rowName = grid.currentRowName();
        int r = grid.currentRow(), c = grid.currentCol();
        content.removeAllViews();
        ArrayList<FocusGrid.Row> rows = new ArrayList<>();
        for (AppRepo.RowSpec rs : model) {
            if (rs.tiles.isEmpty()) continue; // never show an empty row
            FocusGrid.Row row = buildRow(rs);
            content.addView(row.container);
            rows.add(row);
        }
        grid.setRows(rows);
        if (keepFocus) grid.focusKey(key, rowName, r, c, false);
        else grid.focusFirst();
        updateUsbBadge();
        loadImages();
    }

    private void restoreFocus() {
        if (!restorePending || grid.rowCount() == 0) return;
        restorePending = false;
        grid.focusKey(restoreKey, restoreRowName, restoreRow, restoreCol, false);
    }

    // --------------------------------------------------------------- images

    private static String cacheKey(Tile.Spec s) {
        return s.pkg + '|' + s.style;
    }

    private void loadImages() {
        if (grid == null) return;
        final int epoch = imageEpoch;
        final android.content.pm.PackageManager pm = getPackageManager();
        for (FocusGrid.Row row : grid.rows()) {
            for (final Tile t : row.tiles) {
                final Tile.Spec s = t.spec;
                if (s.cn == null || t.hasImage()) continue;
                final boolean hero = s.style == Tile.HERO;
                final String ck = cacheKey(s);
                AppRepo.Img hit = cache.get(ck);
                if (hit != null) {
                    applyImage(t, hit);
                    continue;
                }
                if (!inFlight.add(ck)) continue; // already queued: its result fills every matching tile
                // Icons are baked into the card face at 1:1 (the face is rendered once).
                final int w = hero ? heroWidth(1) : dp(SMALL_W);
                final int h = dp(hero ? HERO_H : SMALL_H);
                final int icon = dp(hero ? HERO_ICON : SMALL_ICON);
                try {
                    io.execute(() -> {
                        final AppRepo.Img img = AppRepo.loadImage(pm, s, w, h, icon);
                        main.post(() -> {
                            if (epoch != imageEpoch) return; // trimmed/evicted meanwhile: stale
                            inFlight.remove(ck);
                            if (inFlight.isEmpty()) scheduleReclaim();
                            if (img == null || isDestroyed()) return;
                            cache.put(ck, img);
                            applyToTiles(ck, img);
                        });
                    });
                } catch (RuntimeException ignored) {
                    inFlight.remove(ck); // executor shut down
                }
            }
        }
    }

    /**
     * A decode batch opens every app's APK (Resources/AssetManager) and leaves xhdpi/xxhdpi
     * drawables behind as garbage: ~5 MB of PSS (foreign .apk mmaps + native bitmap memory)
     * that a 2 MB Java heap would otherwise keep until some unrelated GC. One background GC
     * once the batch is done brings the process back to its ~24 MB steady state at once.
     */
    private void scheduleReclaim() {
        main.removeCallbacks(reclaim);
        main.postDelayed(reclaim, 1500);
    }

    private final Runnable reclaim = () -> {
        if (!inFlight.isEmpty()) return; // another batch started: it reschedules when done
        try {
            io.execute(() -> Runtime.getRuntime().gc());
        } catch (RuntimeException ignored) {
        }
        purgeTextCaches();
    };

    /**
     * Card labels are rasterised once into the card faces, which leaves Skia's glyph cache
     * (up to 2 MB of native heap) and minikin's layout cache full of glyphs that are never
     * drawn again. Drop them once a burst of face rendering is over; the few glyphs still
     * drawn live (clock, row titles) are re-created on demand.
     */
    private static java.lang.reflect.Method freeCaches, freeLayouts;
    private static boolean purgeLookedUp;

    static void purgeTextCaches() {
        if (!purgeEnabled) return;
        try {
            if (!purgeLookedUp) {
                purgeLookedUp = true;
                freeCaches = Canvas.class.getDeclaredMethod("freeCaches");
                freeLayouts = Canvas.class.getDeclaredMethod("freeTextLayoutCaches");
            }
            if (freeCaches != null) freeCaches.invoke(null);
            if (freeLayouts != null) freeLayouts.invoke(null);
        } catch (Throwable ignored) {
            freeCaches = null;
            freeLayouts = null;
        }
    }

    static boolean purgeEnabled = true;

    private final Runnable purge = HomeActivity::purgeTextCaches;

    /** Called by Tile after it rendered a face; purges once the burst is over. */
    void onFaceRendered() {
        main.removeCallbacks(purge);
        main.postDelayed(purge, 2000);
    }

    /** Applies a decoded image to every current tile (any generation of rows) that wants it. */
    private void applyToTiles(String ck, AppRepo.Img img) {
        if (grid == null) return;
        for (FocusGrid.Row row : grid.rows()) {
            for (Tile t : row.tiles) {
                if (t.spec.cn != null && !t.hasImage() && ck.equals(cacheKey(t.spec))) applyImage(t, img);
            }
        }
    }

    private static void applyImage(Tile t, AppRepo.Img img) {
        t.setImage(img.bmp, img.banner);
        if (!img.banner && t.spec.brand == 0 && img.tint != 0) t.setTint(img.tint);
    }

    // ------------------------------------------------------- package changes

    private final BroadcastReceiver packageReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context c, Intent i) {
            Uri data = i.getData();
            if (data != null) evict.add(data.getSchemeSpecificPart());
            scheduleRefresh();
        }
    };

    private final Runnable refresh = new Runnable() {
        @Override
        public void run() {
            final Context app = getApplicationContext();
            final File file = modelFile;
            try {
                io.execute(() -> {
                    final List<AppRepo.RowSpec> m = AppRepo.load(app);
                    final String sig = AppRepo.signature(m);
                    if (!sig.equals(writtenSig)) {
                        AppRepo.writeCache(file, m);
                        writtenSig = sig;
                    }
                    main.post(() -> onModelLoaded(m, sig));
                });
            } catch (RuntimeException ignored) {
            }
        }
    };

    private void scheduleRefresh() {
        main.removeCallbacks(refresh);
        main.postDelayed(refresh, 700);
    }

    private void onModelLoaded(List<AppRepo.RowSpec> m, String sig) {
        if (isDestroyed()) return;
        if (!evict.isEmpty()) {
            for (Iterator<String> it = cache.keySet().iterator(); it.hasNext(); ) {
                String k = it.next();
                String pkg = k.substring(0, k.indexOf('|'));
                if (evict.contains(pkg)) it.remove();
            }
            // A decode of the old APK may still be running: drop every pending result.
            inFlight.clear();
            imageEpoch++;
        }
        boolean first = modelSig == null;
        if (first || !sig.equals(modelSig)) {
            model = m;
            modelSig = sig;
            applyModel(!first);
            if (first) restoreFocus();
        } else if (!evict.isEmpty()) {
            for (FocusGrid.Row row : grid.rows()) {
                for (Tile t : row.tiles) {
                    if (t.spec.pkg != null && evict.contains(t.spec.pkg)) t.setImage(null, false);
                }
            }
            loadImages();
        }
        evict.clear();
    }

    // ---------------------------------------------------------------- status

    private final ConnectivityManager.NetworkCallback netCb = new ConnectivityManager.NetworkCallback() {
        @Override
        public void onCapabilitiesChanged(Network n, NetworkCapabilities caps) {
            showNet(caps);
        }

        @Override
        public void onLinkPropertiesChanged(Network n, LinkProperties lp) {
            setCastIp(ipv4(lp));
        }

        @Override
        public void onLost(Network n) {
            showNet(null);
            setCastIp(null);
        }
    };

    /** Projector IPv4 on the active network, shown on the PixaCast tile (the cast target). */
    private String castIp;

    private static String ipv4(LinkProperties lp) {
        if (lp == null) return null;
        for (LinkAddress la : lp.getLinkAddresses()) {
            java.net.InetAddress a = la.getAddress();
            if (a instanceof java.net.Inet4Address && !a.isLoopbackAddress()) return a.getHostAddress();
        }
        return null;
    }

    private void setCastIp(String ip) {
        if (android.text.TextUtils.equals(ip, castIp)) return;
        castIp = ip;
        updateUsbBadge();
    }

    private void startNetwork() {
        ConnectivityManager cm = getSystemService(ConnectivityManager.class);
        if (cm == null) return;
        try {
            Network an = cm.getActiveNetwork();
            showNet(cm.getNetworkCapabilities(an));
            setCastIp(ipv4(cm.getLinkProperties(an)));
            if (!netRegistered) {
                cm.registerDefaultNetworkCallback(netCb, main);
                netRegistered = true;
            }
        } catch (RuntimeException ignored) {
        }
    }

    private void stopNetwork() {
        if (!netRegistered) return;
        netRegistered = false;
        try {
            getSystemService(ConnectivityManager.class).unregisterNetworkCallback(netCb);
        } catch (RuntimeException ignored) {
        }
    }

    @SuppressWarnings("deprecation")
    private void showNet(NetworkCapabilities caps) {
        if (netText == null) return;
        if (caps == null) {
            netIcon.set(Glyphs.WIFI_OFF, -1);
            netIcon.setLit(false);
            netText.setText("Offline");
            netText.setTextColor(0xFF7F8CA0);
            return;
        }
        netIcon.setLit(true);
        netText.setTextColor(0xFFFFFFFF);
        String text;
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) {
            netIcon.set(Glyphs.ETHERNET, -1);
            text = "Ethernet";
        } else if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
            int rssi = caps.getSignalStrength(); // API 29: build.sh pins minSdk 31
            if (rssi == NetworkCapabilities.SIGNAL_STRENGTH_UNSPECIFIED) {
                try {
                    WifiManager wm = getApplicationContext().getSystemService(WifiManager.class);
                    WifiInfo wi = wm == null ? null : wm.getConnectionInfo();
                    if (wi != null) rssi = wi.getRssi();
                } catch (RuntimeException ignored) {
                }
            }
            int level = rssi == NetworkCapabilities.SIGNAL_STRENGTH_UNSPECIFIED || rssi <= -127
                    ? 3 : Math.max(1, WifiManager.calculateSignalLevel(rssi, 4));
            netIcon.set(Glyphs.WIFI, level);
            text = "Wi-Fi";
        } else {
            netIcon.set(Glyphs.WIFI, -1);
            text = "Online";
        }
        if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)) text += " · No internet";
        netText.setText(text);
    }

    private final BroadcastReceiver btReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context c, Intent i) {
            updateBt();
        }
    };

    /** Visible while Bluetooth is on; glows white only while a device is actually connected. */
    private void updateBt() {
        boolean on = false, connected = false;
        try {
            BluetoothManager bm = getSystemService(BluetoothManager.class);
            BluetoothAdapter a = bm == null ? null : bm.getAdapter();
            on = a != null && a.isEnabled();
            if (on) {
                // A2DP=2 (speakers/headphones), HEADSET=1, HID_HOST=4 (remotes/keyboards),
                // LE_AUDIO=22. Needs BLUETOOTH_CONNECT (granted via 'pm grant' at install).
                for (int p : new int[]{2, 1, 4, 22}) {
                    try {
                        if (a.getProfileConnectionState(p) == android.bluetooth.BluetoothProfile.STATE_CONNECTED) {
                            connected = true;
                            break;
                        }
                    } catch (IllegalArgumentException ignored) {
                    }
                }
            }
        } catch (Throwable ignored) {
            // SecurityException without the runtime permission: show as on-but-not-connected.
        }
        if (btIcon != null) {
            btIcon.setVisibility(on ? View.VISIBLE : View.GONE);
            btIcon.setLit(connected);
        }
    }

    private final BroadcastReceiver mediaReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context c, Intent i) {
            main.removeCallbacks(usbUpdate);
            main.postDelayed(usbUpdate, 400);
        }
    };

    private final Runnable usbUpdate = this::updateUsbBadge;

    private void updateUsbBadge() {
        if (grid == null) return;
        boolean mounted = false;
        try {
            StorageManager sm = getSystemService(StorageManager.class);
            if (sm != null) {
                for (StorageVolume v : sm.getStorageVolumes()) {
                    if (v.isRemovable() && Environment.MEDIA_MOUNTED.equals(v.getState())) {
                        mounted = true;
                        break;
                    }
                }
            }
        } catch (RuntimeException ignored) {
        }
        for (FocusGrid.Row row : grid.rows()) {
            for (Tile t : row.tiles) {
                if (AppRepo.KEY_FILES.equals(t.spec.key)) t.setBadge(mounted ? "USB" : null);
                else if (AppRepo.KEY_PIXACAST.equals(t.spec.key)) t.setBadge(castIp);
            }
        }
    }

    private void safeUnregister(BroadcastReceiver r) {
        try {
            unregisterReceiver(r);
        } catch (RuntimeException ignored) {
        }
    }

    // ---------------------------------------------------------- small views

    /**
     * ScrollView that never auto-scrolls for focus/rectangle requests: FocusGrid owns scrolling.
     * Like the rows horizontally, the page shows whole rows only: everything below the last row
     * that fits at the rest position is clipped (no half-cut title or card peeking in at the
     * bottom), and a small chevron in the bottom gutter says that more rows follow.
     */
    static final class PageScroll extends ScrollView {
        private static Bitmap chevronDown;
        private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
        /** Room under the last whole row for the focused card's glow. */
        private final int slack;
        /** FocusGrid's scroll target (-1 = not known yet: no clipping). */
        private int restY = -1;

        PageScroll(Context c) {
            super(c);
            float dd = c.getResources().getDisplayMetrics().density;
            slack = Math.round(12 * dd);
            if (chevronDown == null) {
                int w = Math.round(26 * dd), h = Math.round(14 * dd);
                Bitmap b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
                Canvas cc = new Canvas(b);
                Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
                p.setStyle(Paint.Style.STROKE);
                p.setStrokeWidth(2.6f * dd);
                p.setStrokeCap(Paint.Cap.ROUND);
                p.setStrokeJoin(Paint.Join.ROUND);
                p.setColor(0xB3DCE6F4);
                android.graphics.Path path = new android.graphics.Path();
                float in = 2.6f * dd;
                path.moveTo(in, in);
                path.lineTo(w / 2f, h - in);
                path.lineTo(w - in, in);
                cc.drawPath(path, p);
                cc.setBitmap(null);
                chevronDown = b;
            }
        }

        void setRest(int y) {
            if (y == restY) return;
            restY = y;
            invalidate();
        }

        @Override
        protected void dispatchDraw(Canvas c) {
            View child = getChildCount() > 0 ? getChildAt(0) : null;
            if (restY < 0 || !(child instanceof ViewGroup)) {
                super.dispatchDraw(c);
                return;
            }
            ViewGroup content = (ViewGroup) child;
            int h = getHeight(), viewBottom = h - getPaddingBottom();
            int limit = -1;
            boolean more = false;
            for (int i = 0; i < content.getChildCount(); i++) {
                View row = content.getChildAt(i);
                if (row.getVisibility() == View.GONE) continue;
                int b = content.getTop() + row.getBottom() - restY;
                if (b <= viewBottom) {
                    limit = b;
                } else {
                    more = true;
                    break;
                }
            }
            if (limit < 0) {
                super.dispatchDraw(c);
                return;
            }
            // Fixed in screen space (relative to the rest position), so while the page
            // animates, rows slide in and out under this edge instead of popping.
            int clipB = Math.min(h, limit + slack);
            int sy = getScrollY();
            int save = c.save();
            c.clipRect(0, sy, getWidth(), sy + clipB);
            super.dispatchDraw(c);
            c.restoreToCount(save);
            Bitmap ch = chevronDown;
            if (more && h - clipB >= ch.getHeight()) {
                c.drawBitmap(ch, (getWidth() - ch.getWidth()) / 2f,
                        sy + clipB + (h - clipB - ch.getHeight()) / 2f, paint);
            }
        }

        @Override
        public boolean requestChildRectangleOnScreen(View child, Rect r, boolean immediate) {
            return false;
        }
    }

    /**
     * A card row. FocusGrid only ever rests it on whole cards; when the row scrolls, the
     * cards that are out of the safe area are clipped at the edge of the gap next to it,
     * so no half-cut neighbour ever shows, and a small chevron in the gutter says that
     * more cards follow on that side. Rows that fit are not clipped at all (the focus
     * glow may spill into the gutter).
     */
    static final class RowScroll extends HorizontalScrollView {
        private static Bitmap chevron; // pointing right; mirrored for the left side
        private final int edge;
        private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);

        RowScroll(Context c, int edge) {
            super(c);
            this.edge = edge;
            if (chevron == null) {
                float dd = c.getResources().getDisplayMetrics().density;
                int w = Math.round(14 * dd), h = Math.round(26 * dd);
                Bitmap b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
                Canvas cc = new Canvas(b);
                Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
                p.setStyle(Paint.Style.STROKE);
                p.setStrokeWidth(2.6f * dd);
                p.setStrokeCap(Paint.Cap.ROUND);
                p.setStrokeJoin(Paint.Join.ROUND);
                p.setColor(0xB3DCE6F4);
                android.graphics.Path path = new android.graphics.Path();
                float in = 2.6f * dd;
                path.moveTo(in, in);
                path.lineTo(w - in, h / 2f);
                path.lineTo(in, h - in);
                cc.drawPath(path, p);
                cc.setBitmap(null);
                chevron = b;
            }
        }

        @Override
        protected void dispatchDraw(Canvas c) {
            View strip = getChildCount() > 0 ? getChildAt(0) : null;
            int range = strip == null ? 0
                    : strip.getWidth() - (getWidth() - getPaddingLeft() - getPaddingRight());
            if (range <= 0) {
                super.dispatchDraw(c);
                return;
            }
            int sx = getScrollX(), w = getWidth(), h = getHeight();
            int save = c.save();
            c.clipRect(sx + edge, -h, sx + w - edge, 2 * h);
            super.dispatchDraw(c);
            c.restoreToCount(save);
            Bitmap ch = chevron;
            float top = getPaddingTop() + (strip.getHeight() - ch.getHeight()) / 2f;
            float gx = (edge - ch.getWidth()) / 2f;
            if (sx < range) c.drawBitmap(ch, sx + w - edge + gx, top, paint);
            if (sx > 0) {
                c.save();
                c.scale(-1f, 1f, sx + gx + ch.getWidth() / 2f, 0f);
                c.drawBitmap(ch, sx + gx, top, paint);
                c.restore();
            }
        }

        @Override
        public boolean requestChildRectangleOnScreen(View child, Rect r, boolean immediate) {
            return false;
        }
    }

    /** Tile strip that draws the focused card last, so its glow/ring sit above its neighbours. */
    static final class Strip extends LinearLayout {
        private int front = -1;

        Strip(Context c) {
            super(c);
            setChildrenDrawingOrderEnabled(true);
        }

        void drawLast(View v) {
            int i = indexOfChild(v);
            if (i != front) {
                front = i;
                invalidate();
            }
        }

        @Override
        protected int getChildDrawingOrder(int count, int i) {
            int f = front;
            if (f < 0 || f >= count) return i;
            if (i == count - 1) return f;
            return i < f ? i : i + 1;
        }
    }

    /** Vertical alpha ramp (transparent at the top) as a 1 px wide stretched bitmap. */
    static final class FadeView extends View {
        private final Bitmap ramp;
        private final Paint paint = new Paint(Paint.FILTER_BITMAP_FLAG);
        private final Rect dst = new Rect();

        FadeView(Context c, int color, int h) {
            super(c);
            int n = Math.max(2, h);
            ramp = Bitmap.createBitmap(1, n, Bitmap.Config.ARGB_8888);
            int rgb = color & 0x00FFFFFF;
            for (int y = 0; y < n; y++) {
                float t = Math.min(1f, y / (n * 0.7f));   // opaque for the lowest 30%
                t = t * t * (3 - 2 * t);                  // smoothstep
                ramp.setPixel(0, y, (Math.round(t * 255) << 24) | rgb);
            }
            setFocusable(false);
            setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            setWillNotDraw(false);
        }

        @Override
        public boolean hasOverlappingRendering() {
            return false;
        }

        @Override
        protected void onDraw(Canvas c) {
            dst.set(0, 0, getWidth(), getHeight());
            c.drawBitmap(ramp, null, dst, paint);
        }
    }

    /** Status-bar icon drawn with {@link Glyphs}, cached as a bitmap (no per-frame AA paths). */
    static final class GlyphView extends View {
        private int glyph;
        private int level = -1;
        /** Connected: solid white. Not connected: dim grey. */
        private boolean lit;
        private Bitmap cached;
        private final float dd;
        private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);

        private static final int LIT = 0xFFFFFFFF;
        private static final int DIM = 0xFF5D6B80;

        GlyphView(Context c, int glyph) {
            super(c);
            this.glyph = glyph;
            dd = c.getResources().getDisplayMetrics().density;
            stroke.setStyle(Paint.Style.STROKE);
            stroke.setStrokeWidth(2f * dd);
            stroke.setStrokeCap(Paint.Cap.ROUND);
            stroke.setStrokeJoin(Paint.Join.ROUND);
            setFocusable(false);
            applyColor();
        }

        private void applyColor() {
            int col = lit ? LIT : DIM;
            stroke.setColor(col);
            fill.setColor(col);
        }

        void set(int g, int lvl) {
            if (g == glyph && lvl == level) return;
            glyph = g;
            level = lvl;
            cached = null;
            invalidate();
        }

        void setLit(boolean on) {
            if (on == lit) return;
            lit = on;
            applyColor();
            cached = null;
            invalidate();
        }

        @Override
        protected void onSizeChanged(int w, int h, int ow, int oh) {
            super.onSizeChanged(w, h, ow, oh);
            cached = null;
        }

        @Override
        protected void onDraw(Canvas c) {
            int w = getWidth(), h = getHeight();
            if (w <= 0 || h <= 0) return;
            if (cached == null) {
                cached = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
                Canvas cc = new Canvas(cached);
                float s = Math.min(w, h);
                Glyphs.draw(cc, glyph, (w - s) / 2f, (h - s) / 2f, s, stroke, fill, 0xFF0A1222, level);
                cc.setBitmap(null);
            }
            c.drawBitmap(cached, 0, 0, null);
        }
    }
}
