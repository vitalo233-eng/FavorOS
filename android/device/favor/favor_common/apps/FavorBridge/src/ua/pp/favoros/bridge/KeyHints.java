package ua.pp.favoros.bridge;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.hardware.display.DisplayManager;
import android.view.Display;
import android.view.View;
import android.view.WindowManager;

import java.util.ArrayList;
import java.util.List;

/** Names of keys written over a game where its buttons are. Clicks and fingers go through. */
final class KeyHints extends View {
    private static final class Hint {
        float x, y;
        String name;
    }

    private final List<Hint> hints = new ArrayList<>();
    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint edge = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint text = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final RectF box = new RectF();

    private KeyHints(Context context) {
        super(context);
        fill.setColor(0x80101828);
        edge.setStyle(Paint.Style.STROKE);
        edge.setColor(0x66FFFFFF);
        text.setColor(0xE6FFFFFF);
        text.setTextAlign(Paint.Align.CENTER);
        text.setTypeface(Typeface.create(Typeface.DEFAULT, 700, false));
    }

    /** Fields are «x|y|name», from `from` on. Null when there is nowhere to show them. */
    static KeyHints show(Context context, int display, String[] fields, int from) {
        Display d = context.getSystemService(DisplayManager.class).getDisplay(display);
        if (d == null) return null;
        Context there = context.createWindowContext(d,
                WindowManager.LayoutParams.TYPE_SECURE_SYSTEM_OVERLAY, null);
        KeyHints view = new KeyHints(there);
        for (int i = from; i < fields.length; i++) {
            String[] f = fields[i].split("\\|", 3);
            if (f.length < 3 || f[2].isEmpty()) continue;
            Hint h = new Hint();
            h.x = Float.parseFloat(f[0]);
            h.y = Float.parseFloat(f[1]);
            h.name = f[2];
            view.hints.add(h);
        }
        WindowManager.LayoutParams p = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.MATCH_PARENT, WindowManager.LayoutParams.MATCH_PARENT,
                WindowManager.LayoutParams.TYPE_SECURE_SYSTEM_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                        | WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS
                        | WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED,
                PixelFormat.TRANSLUCENT);
        p.setFitInsetsTypes(0);
        p.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
        p.setTitle("FavorOS key hints");
        there.getSystemService(WindowManager.class).addView(view, p);
        return view;
    }

    void hide() {
        getContext().getSystemService(WindowManager.class).removeViewImmediate(this);
    }

    @Override
    protected void onDraw(Canvas c) {
        float dp = getResources().getDisplayMetrics().density;
        float size = Math.max(11 * dp, Math.min(getWidth(), getHeight()) * 0.022f);
        text.setTextSize(size);
        edge.setStrokeWidth(Math.max(1, dp));
        Paint.FontMetrics m = text.getFontMetrics();
        float high = size * 1.75f;
        for (Hint h : hints) {
            float wide = Math.max(high, text.measureText(h.name) + size * 1.1f);
            // Beside the finger, so that the game's own button stays in sight.
            float x = Math.max(wide / 2, Math.min(getWidth() - wide / 2, h.x * getWidth()));
            float y = Math.max(high / 2, Math.min(getHeight() - high / 2,
                    h.y * getHeight() + high * 1.2f));
            box.set(x - wide / 2, y - high / 2, x + wide / 2, y + high / 2);
            c.drawRoundRect(box, high * 0.32f, high * 0.32f, fill);
            c.drawRoundRect(box, high * 0.32f, high * 0.32f, edge);
            c.drawText(h.name, x, y - (m.ascent + m.descent) / 2, text);
        }
    }
}
