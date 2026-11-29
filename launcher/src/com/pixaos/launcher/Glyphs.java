package com.pixaos.launcher;

import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;

/**
 * Tiny stroke-drawn icon set so every system tile looks consistent and costs
 * no bitmaps. Coordinates are in a unit square, scaled to the requested size.
 * Only called from onDraw (paths are reused, nothing is allocated per frame).
 */
final class Glyphs {
    static final int CAST = 0;
    static final int MIRACAST = 1;
    static final int HDMI = 2;
    static final int FOLDER = 3;
    static final int BLUETOOTH = 4;
    static final int SETTINGS = 5;
    static final int WIFI = 6;
    static final int KEYSTONE = 7;
    static final int PICTURE = 8;
    static final int SOUND = 9;
    static final int APPS = 10;
    static final int ETHERNET = 11;
    static final int WIFI_OFF = 12;
    static final int INPUTS = 13;
    static final int MEMORY = 14;
    static final int HOME = 15;
    static final int PIXACAST = 16;

    private static final Path P = new Path();
    private static final RectF R = new RectF();

    private Glyphs() {}

    /**
     * @param stroke stroke paint (colour/width already set by caller)
     * @param fill   fill paint with the same colour as stroke
     * @param bg     card colour (currently unused: overlaps are clipped, not knocked out)
     * @param level  signal level 0..3 for WIFI (ignored otherwise, -1 = full)
     */
    static void draw(Canvas c, int id, float left, float top, float s,
                     Paint stroke, Paint fill, int bg, int level) {
        c.save();
        c.translate(left, top);
        switch (id) {
            case CAST: {
                P.reset();
                P.moveTo(x(.10f, s), x(.44f, s));
                P.lineTo(x(.10f, s), x(.20f, s));
                P.lineTo(x(.90f, s), x(.20f, s));
                P.lineTo(x(.90f, s), x(.80f, s));
                P.lineTo(x(.56f, s), x(.80f, s));
                c.drawPath(P, stroke);
                arc(c, .10f, .80f, .14f, 270, 90, s, stroke);
                arc(c, .10f, .80f, .28f, 270, 90, s, stroke);
                c.drawCircle(x(.12f, s), x(.78f, s), x(.035f, s), fill);
                break;
            }
            case MIRACAST: {
                // Phone first, then the monitor with the phone (plus its stroke) clipped
                // out: a flat bg-coloured knock-out would not match the gradient card.
                float pl = x(.62f, s), pt = x(.40f, s), pr = x(.94f, s), pb = x(.90f, s);
                R.set(pl, pt, pr, pb);
                c.drawRoundRect(R, x(.05f, s), x(.05f, s), stroke);
                c.drawCircle(x(.78f, s), x(.82f, s), x(.025f, s), fill);
                float g = stroke.getStrokeWidth();
                c.save();
                c.clipOutRect(pl - g, pt - g, pr + g, pb + g); // API 26+
                rect(c, .06f, .18f, .74f, .66f, s, stroke);
                c.drawLine(x(.30f, s), x(.80f, s), x(.50f, s), x(.80f, s), stroke);
                c.drawLine(x(.40f, s), x(.66f, s), x(.40f, s), x(.80f, s), stroke);
                c.restore();
                break;
            }
            case HDMI: {
                P.reset();
                P.moveTo(x(.10f, s), x(.34f, s));
                P.lineTo(x(.90f, s), x(.34f, s));
                P.lineTo(x(.90f, s), x(.54f, s));
                P.lineTo(x(.76f, s), x(.68f, s));
                P.lineTo(x(.24f, s), x(.68f, s));
                P.lineTo(x(.10f, s), x(.54f, s));
                P.close();
                c.drawPath(P, stroke);
                c.drawLine(x(.28f, s), x(.50f, s), x(.72f, s), x(.50f, s), stroke);
                break;
            }
            case FOLDER: {
                P.reset();
                P.moveTo(x(.10f, s), x(.24f, s));
                P.lineTo(x(.40f, s), x(.24f, s));
                P.lineTo(x(.49f, s), x(.34f, s));
                P.lineTo(x(.90f, s), x(.34f, s));
                P.lineTo(x(.90f, s), x(.78f, s));
                P.lineTo(x(.10f, s), x(.78f, s));
                P.close();
                c.drawPath(P, stroke);
                c.drawLine(x(.10f, s), x(.44f, s), x(.90f, s), x(.44f, s), stroke);
                break;
            }
            case BLUETOOTH: {
                P.reset();
                P.moveTo(x(.30f, s), x(.31f, s));
                P.lineTo(x(.70f, s), x(.67f, s));
                P.lineTo(x(.50f, s), x(.86f, s));
                P.lineTo(x(.50f, s), x(.14f, s));
                P.lineTo(x(.70f, s), x(.33f, s));
                P.lineTo(x(.30f, s), x(.69f, s));
                c.drawPath(P, stroke);
                break;
            }
            case SETTINGS: {
                float cx = x(.5f, s), cy = x(.5f, s);
                c.drawCircle(cx, cy, x(.25f, s), stroke);
                c.drawCircle(cx, cy, x(.09f, s), stroke);
                float w = stroke.getStrokeWidth();
                stroke.setStrokeWidth(w * 2.2f);
                Paint.Cap cap = stroke.getStrokeCap();
                stroke.setStrokeCap(Paint.Cap.BUTT);
                for (int i = 0; i < 8; i++) {
                    double a = Math.PI / 4 * i;
                    float cos = (float) Math.cos(a), sin = (float) Math.sin(a);
                    c.drawLine(cx + cos * x(.27f, s), cy + sin * x(.27f, s),
                            cx + cos * x(.37f, s), cy + sin * x(.37f, s), stroke);
                }
                stroke.setStrokeWidth(w);
                stroke.setStrokeCap(cap);
                break;
            }
            case WIFI:
            case WIFI_OFF: {
                int lv = level < 0 ? 3 : level;
                int a0 = stroke.getAlpha();
                for (int i = 0; i < 3; i++) {
                    float r = .18f + .16f * i;
                    stroke.setAlpha(id == WIFI && i < lv ? a0 : a0 / 3);
                    arc(c, .5f, .80f, r, 225, 90, s, stroke);
                }
                stroke.setAlpha(a0);
                c.drawCircle(x(.5f, s), x(.80f, s), x(.05f, s), fill);
                if (id == WIFI_OFF) {
                    c.drawLine(x(.18f, s), x(.18f, s), x(.82f, s), x(.82f, s), stroke);
                }
                break;
            }
            case KEYSTONE: {
                P.reset();
                P.moveTo(x(.24f, s), x(.24f, s));
                P.lineTo(x(.76f, s), x(.24f, s));
                P.lineTo(x(.90f, s), x(.76f, s));
                P.lineTo(x(.10f, s), x(.76f, s));
                P.close();
                c.drawPath(P, stroke);
                float d = x(.055f, s);
                c.drawCircle(x(.24f, s), x(.24f, s), d, fill);
                c.drawCircle(x(.76f, s), x(.24f, s), d, fill);
                c.drawCircle(x(.90f, s), x(.76f, s), d, fill);
                c.drawCircle(x(.10f, s), x(.76f, s), d, fill);
                break;
            }
            case PICTURE: {
                rect(c, .10f, .20f, .90f, .80f, s, stroke);
                P.reset();
                P.moveTo(x(.16f, s), x(.74f, s));
                P.lineTo(x(.38f, s), x(.48f, s));
                P.lineTo(x(.54f, s), x(.64f, s));
                P.lineTo(x(.66f, s), x(.52f, s));
                P.lineTo(x(.84f, s), x(.74f, s));
                c.drawPath(P, stroke);
                c.drawCircle(x(.68f, s), x(.35f, s), x(.06f, s), fill);
                break;
            }
            case SOUND: {
                P.reset();
                P.moveTo(x(.12f, s), x(.40f, s));
                P.lineTo(x(.28f, s), x(.40f, s));
                P.lineTo(x(.48f, s), x(.22f, s));
                P.lineTo(x(.48f, s), x(.78f, s));
                P.lineTo(x(.28f, s), x(.60f, s));
                P.lineTo(x(.12f, s), x(.60f, s));
                P.close();
                c.drawPath(P, stroke);
                arc(c, .50f, .50f, .14f, -45, 90, s, stroke);
                arc(c, .50f, .50f, .28f, -45, 90, s, stroke);
                break;
            }
            case APPS: {
                float q = .24f;
                float[] o = {.18f, .58f};
                for (float oy : o) {
                    for (float ox : o) {
                        R.set(x(ox, s), x(oy, s), x(ox + q, s), x(oy + q, s));
                        c.drawRoundRect(R, x(.05f, s), x(.05f, s), stroke);
                    }
                }
                break;
            }
            case ETHERNET: {
                rect(c, .36f, .14f, .64f, .38f, s, stroke);
                c.drawLine(x(.5f, s), x(.38f, s), x(.5f, s), x(.54f, s), stroke);
                c.drawLine(x(.20f, s), x(.54f, s), x(.80f, s), x(.54f, s), stroke);
                c.drawLine(x(.20f, s), x(.54f, s), x(.20f, s), x(.64f, s), stroke);
                c.drawLine(x(.80f, s), x(.54f, s), x(.80f, s), x(.64f, s), stroke);
                rect(c, .08f, .64f, .32f, .86f, s, stroke);
                rect(c, .68f, .64f, .92f, .86f, s, stroke);
                break;
            }
            case INPUTS: {
                rect(c, .10f, .22f, .78f, .70f, s, stroke);
                P.reset();
                P.moveTo(x(.56f, s), x(.84f, s));
                P.lineTo(x(.92f, s), x(.84f, s));
                P.moveTo(x(.80f, s), x(.74f, s));
                P.lineTo(x(.92f, s), x(.84f, s));
                P.lineTo(x(.80f, s), x(.94f, s));
                c.drawPath(P, stroke);
                break;
            }
            case MEMORY: {
                rect(c, .22f, .22f, .78f, .78f, s, stroke);
                for (int i = 0; i < 3; i++) {
                    float p = .34f + .16f * i;
                    c.drawLine(x(p, s), x(.08f, s), x(p, s), x(.22f, s), stroke);
                    c.drawLine(x(p, s), x(.78f, s), x(p, s), x(.92f, s), stroke);
                }
                break;
            }
            case HOME: {
                P.reset();
                P.moveTo(x(.10f, s), x(.48f, s));   // roof
                P.lineTo(x(.50f, s), x(.14f, s));
                P.lineTo(x(.90f, s), x(.48f, s));
                P.moveTo(x(.22f, s), x(.38f, s));   // walls
                P.lineTo(x(.22f, s), x(.86f, s));
                P.lineTo(x(.78f, s), x(.86f, s));
                P.lineTo(x(.78f, s), x(.38f, s));
                c.drawPath(P, stroke);
                rect(c, .42f, .60f, .58f, .86f, s, stroke); // door
                break;
            }
            case PIXACAST: {
                // Laptop with a play mark, beaming to the right.
                rect(c, .08f, .24f, .60f, .60f, s, stroke);                  // screen
                c.drawLine(x(.02f, s), x(.72f, s), x(.66f, s), x(.72f, s), stroke); // deck
                P.reset();
                P.moveTo(x(.28f, s), x(.33f, s));
                P.lineTo(x(.43f, s), x(.42f, s));
                P.lineTo(x(.28f, s), x(.51f, s));
                P.close();
                c.drawPath(P, fill);
                arc(c, .62f, .42f, .14f, -48, 96, s, stroke);
                arc(c, .62f, .42f, .27f, -48, 96, s, stroke);
                break;
            }
            default:
                break;
        }
        c.restore();
    }

    private static float x(float f, float s) {
        return f * s;
    }

    private static void rect(Canvas c, float l, float t, float r, float b, float s, Paint p) {
        R.set(l * s, t * s, r * s, b * s);
        c.drawRoundRect(R, .04f * s, .04f * s, p);
    }

    private static void arc(Canvas c, float cx, float cy, float r, float start, float sweep,
                            float s, Paint p) {
        R.set((cx - r) * s, (cy - r) * s, (cx + r) * s, (cy + r) * s);
        c.drawArc(R, start, sweep, false, p);
    }
}
