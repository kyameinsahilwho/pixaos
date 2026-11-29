package com.pixaos.launcher;

import android.animation.ValueAnimator;
import android.view.View;
import android.view.animation.DecelerateInterpolator;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;

/**
 * Explicit 2-D focus model. Android's FocusFinder is never consulted:
 * LEFT/RIGHT move inside a row and stop at its ends, UP/DOWN go to the
 * adjacent row and pick the tile whose on-screen centre is closest to the
 * current one. All scroll positions are computed from the model's own
 * scroll targets, so fast key repeats stay deterministic while animations
 * are still running.
 */
final class FocusGrid {

    static final class Row {
        final String name;
        final View container;
        final TextView title;
        final HorizontalScrollView hsv;
        final LinearLayout strip;
        final ArrayList<Tile> tiles = new ArrayList<>();
        int lastCol;
        int targetX;
        ValueAnimator anim;

        Row(String name, View container, TextView title, HorizontalScrollView hsv, LinearLayout strip) {
            this.name = name;
            this.container = container;
            this.title = title;
            this.hsv = hsv;
            this.strip = strip;
        }
    }

    private static final int SCROLL_MS = 240;
    private static final DecelerateInterpolator DECEL = new DecelerateInterpolator(1.6f);
    private static final int TITLE_ON = 0xFFFFFFFF;
    private static final int TITLE_OFF = 0xFFA9B8CE;

    /** Told after every model focus change (cheap persistence of the position). */
    interface Listener {
        void onFocusMoved(FocusGrid g);
    }

    private Listener listener;

    private final ArrayList<Row> rows = new ArrayList<>();
    private final ScrollView page;
    private int r = -1, c = -1;
    private int targetY;
    private ValueAnimator pageAnim;
    /** One-shot listener waiting for the next page layout (null = none pending). */
    private View.OnLayoutChangeListener layoutWait;

    FocusGrid(ScrollView page, float density) {
        this.page = page;
    }

    void setListener(Listener l) {
        listener = l;
    }

    /**
     * Replaces the rows. Horizontal state (remembered column, scroll target) is
     * carried over from the old row with the same name, clamped to the new size;
     * the actual scroll offsets are applied once the new rows are laid out.
     */
    void setRows(List<Row> newRows) {
        HashMap<String, Row> old = new HashMap<>();
        for (Row row : rows) {
            cancel(row.anim);
            old.put(row.name, row);
        }
        rows.clear();
        rows.addAll(newRows);
        for (Row row : rows) {
            row.title.setTextColor(TITLE_OFF);
            Row prev = old.get(row.name);
            if (prev != null && !row.tiles.isEmpty()) {
                row.lastCol = Math.max(0, Math.min(prev.lastCol, row.tiles.size() - 1));
                row.targetX = Math.max(0, prev.targetX); // clamped to the real width after layout
            }
        }
        r = c = -1;
        targetY = page.getScrollY();
        if (!old.isEmpty()) waitForLayout();
    }

    int rowCount() {
        return rows.size();
    }

    List<Row> rows() {
        return rows;
    }

    Tile current() {
        if (r < 0 || r >= rows.size()) return null;
        Row row = rows.get(r);
        return c >= 0 && c < row.tiles.size() ? row.tiles.get(c) : null;
    }

    String currentKey() {
        Tile t = current();
        return t == null ? null : t.spec.key;
    }

    String currentRowName() {
        return r < 0 || r >= rows.size() ? null : rows.get(r).name;
    }

    int currentRow() {
        return r;
    }

    int currentCol() {
        return c;
    }

    /** LEFT/RIGHT: stays inside the row, no wrap. */
    boolean moveH(int dx) {
        if (current() == null) return focusFirst();
        int nc = c + dx;
        if (nc < 0 || nc >= rows.get(r).tiles.size()) return false;
        focus(r, nc, true);
        return true;
    }

    /** UP/DOWN: adjacent row, nearest on-screen horizontal centre. */
    boolean moveV(int dy) {
        if (current() == null) return focusFirst();
        int nr = r + dy;
        if (nr < 0 || nr >= rows.size()) return false;
        float cx = screenCenter(rows.get(r), c);
        Row target = rows.get(nr);
        int best = 0;
        float bestDist = Float.MAX_VALUE;
        for (int i = 0; i < target.tiles.size(); i++) {
            float dist = Math.abs(screenCenter(target, i) - cx);
            // strict '<' keeps the leftmost on ties; prefer remembered column on exact tie
            if (dist < bestDist - 0.5f || (Math.abs(dist - bestDist) <= 0.5f && i == target.lastCol)) {
                bestDist = dist;
                best = i;
            }
        }
        focus(nr, best, true);
        return true;
    }

    boolean focusFirst() {
        if (rows.isEmpty()) return false;
        focus(0, 0, false);
        return true;
    }

    /**
     * Re-select by key after a rebuild. If the key is gone, prefer the row with
     * the same name (so a vanished row never sends focus to an unrelated one),
     * then fall back to the same row/col index (clamped).
     */
    void focusKey(String key, String rowName, int fallbackRow, int fallbackCol, boolean animate) {
        if (rows.isEmpty()) return;
        if (key != null) {
            for (int i = 0; i < rows.size(); i++) {
                List<Tile> ts = rows.get(i).tiles;
                for (int j = 0; j < ts.size(); j++) {
                    if (key.equals(ts.get(j).spec.key)) {
                        focus(i, j, animate);
                        return;
                    }
                }
            }
        }
        int nr = -1;
        if (rowName != null) {
            for (int i = 0; i < rows.size(); i++) {
                if (rowName.equals(rows.get(i).name)) {
                    nr = i;
                    break;
                }
            }
        }
        if (nr < 0) nr = Math.max(0, Math.min(fallbackRow, rows.size() - 1));
        int nc = Math.max(0, Math.min(fallbackCol, rows.get(nr).tiles.size() - 1));
        focus(nr, nc, animate);
    }

    /** HOME pressed while already home: back to the first tile, all rows to start. */
    void reset(boolean animate) {
        if (rows.isEmpty()) return;
        for (Row row : rows) {
            row.lastCol = 0;
            row.targetX = 0;
            row.anim = scroll(row.hsv, row.anim, true, 0, animate);
        }
        focus(0, 0, animate);
    }

    /** Something else moved View focus (touch, accessibility): adopt it. */
    void syncTo(Tile t) {
        Tile cur = current();
        if (cur == t) return;
        for (int i = 0; i < rows.size(); i++) {
            int j = rows.get(i).tiles.indexOf(t);
            if (j >= 0) {
                focus(i, j, true);
                return;
            }
        }
    }

    /** Make sure the framework focus and the scroll offsets agree with the model (after resume etc). */
    void reassert() {
        Tile t = current();
        if (t == null) {
            focusFirst();
            return;
        }
        t.setActive(true, false);
        if (!t.isFocused()) t.requestFocus();
        scrollIntoView(false);
    }

    void focus(int nr, int nc, boolean animate) {
        Tile old = current();
        int oldRow = r;
        r = nr;
        c = nc;
        Row row = rows.get(nr);
        row.lastCol = nc;
        Tile t = row.tiles.get(nc);
        if (old != null && old != t) old.setActive(false, animate);
        t.setActive(true, animate);
        if (!t.isFocused()) t.requestFocus();
        if (oldRow != nr) {
            if (oldRow >= 0 && oldRow < rows.size()) rows.get(oldRow).title.setTextColor(TITLE_OFF);
            row.title.setTextColor(TITLE_ON);
        }
        scrollIntoView(animate);
        if (old != t && listener != null) listener.onFocusMoved(this);
    }

    /**
     * Defers {@link #scrollIntoView} until the page has really been laid out.
     * A bounded post() retry is not enough: while the activity is stopped the
     * view root skips layout entirely, so the retries would run out unseen.
     */
    private void waitForLayout() {
        if (layoutWait != null) return;
        layoutWait = new View.OnLayoutChangeListener() {
            @Override
            public void onLayoutChange(View v, int left, int top, int right, int bottom,
                                       int oldLeft, int oldTop, int oldRight, int oldBottom) {
                v.removeOnLayoutChangeListener(this);
                if (layoutWait != this) return;
                // isLaidOut() only becomes true once layout() returns: finish after it.
                v.post(() -> {
                    if (layoutWait != this) return;
                    layoutWait = null;
                    applyRowScrolls();
                    scrollIntoView(false);
                });
            }
        };
        page.addOnLayoutChangeListener(layoutWait);
        page.requestLayout();
    }

    /** Puts every idle row at its remembered scroll target (after a rebuild). */
    private void applyRowScrolls() {
        for (int i = 0; i < rows.size(); i++) {
            Row row = rows.get(i);
            if (i == r || !row.hsv.isLaidOut() || (row.anim != null && row.anim.isRunning())) continue;
            int viewport = row.hsv.getWidth() - row.hsv.getPaddingLeft() - row.hsv.getPaddingRight();
            row.targetX = clamp(row.targetX, 0, Math.max(0, row.strip.getWidth() - viewport));
            if (row.hsv.getScrollX() != row.targetX) row.hsv.setScrollX(row.targetX);
        }
    }

    private void scrollIntoView(boolean animate) {
        if (r < 0 || r >= rows.size()) return;
        Row row = rows.get(r);
        if (!page.isLaidOut() || !row.hsv.isLaidOut()) {
            waitForLayout();
            return;
        }
        Tile t = row.tiles.get(c);

        // Horizontal: the row only ever rests with a whole card at the left edge of the safe
        // area (cards are sized so a page of them fills it exactly), so no card is ever cut.
        // k = first visible card; it moves only as far as needed to show the focused one.
        int viewport = row.hsv.getWidth() - row.hsv.getPaddingLeft() - row.hsv.getPaddingRight();
        int maxX = Math.max(0, row.strip.getWidth() - viewport);
        int sx = 0;
        if (maxX > 0) {
            int n = row.tiles.size();
            int cur = clamp(row.targetX, 0, maxX);
            int k = 0;
            while (k < n - 1 && row.tiles.get(k).getLeft() < cur) k++;
            if (c < k) k = c;
            while (k < c && t.getRight() - row.tiles.get(k).getLeft() > viewport) k++;
            sx = clamp(row.tiles.get(k).getLeft(), 0, maxX);
        }
        // Only (re)start when the target moves, or when idle but off target: restarting an
        // in-flight animation towards the same target makes the decelerate curve lurch.
        boolean running = row.anim != null && row.anim.isRunning();
        if (sx != row.targetX || (!running && row.hsv.getScrollX() != sx)) {
            row.targetX = sx;
            row.anim = scroll(row.hsv, row.anim, true, sx, animate);
        }

        // Vertical: the page always rests on a whole row (its title at the top edge), never on
        // a half-cut card. The first visible row is the earliest one that still lets the
        // focused row fit completely, so each row has exactly one scroll position whichever
        // direction it is reached from. The content has bottom padding >= the viewport, so
        // every row top is a reachable scroll offset.
        View content = page.getChildAt(0);
        int vh = page.getHeight() - page.getPaddingTop() - page.getPaddingBottom();
        int maxY = Math.max(0, content.getHeight() - vh);
        int bottom = row.container.getBottom();
        int sy = row.container.getTop();
        for (int i = 0; i <= r; i++) {
            int top = rows.get(i).container.getTop();
            if (bottom - top <= vh) {
                sy = top;
                break;
            }
        }
        sy = clamp(sy, 0, maxY);
        if (page instanceof HomeActivity.PageScroll) ((HomeActivity.PageScroll) page).setRest(sy);
        boolean pRunning = pageAnim != null && pageAnim.isRunning();
        if (sy != targetY || (!pRunning && page.getScrollY() != sy)) {
            targetY = sy;
            pageAnim = scroll(page, pageAnim, false, sy, animate);
        }
    }

    private float screenCenter(Row row, int i) {
        Tile t = row.tiles.get(i);
        return row.hsv.getPaddingLeft() + t.getLeft() + t.getWidth() / 2f - row.targetX;
    }

    private static ValueAnimator scroll(final View v, ValueAnimator old, final boolean horizontal,
                                        final int to, boolean animate) {
        cancel(old);
        final int from = horizontal ? v.getScrollX() : v.getScrollY();
        if (!animate || from == to) {
            if (horizontal) v.setScrollX(to);
            else v.setScrollY(to);
            return null;
        }
        ValueAnimator a = ValueAnimator.ofFloat(0f, 1f);
        a.setDuration(SCROLL_MS);
        a.setInterpolator(DECEL);
        a.addUpdateListener(an -> {
            int val = from + Math.round((to - from) * an.getAnimatedFraction());
            if (horizontal) v.setScrollX(val);
            else v.setScrollY(val);
        });
        a.start();
        return a;
    }

    private static void cancel(ValueAnimator a) {
        if (a != null) a.cancel();
    }

    private static int clamp(int v, int lo, int hi) {
        return v < lo ? lo : (v > hi ? hi : v);
    }
}
