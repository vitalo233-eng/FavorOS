package ua.pp.favoros.bridge;

import android.content.ComponentName;
import android.content.Context;
import android.graphics.Matrix;
import android.graphics.RectF;
import android.inputmethodservice.InputMethodService;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.ResultReceiver;
import android.provider.Settings;
import android.text.InputType;
import android.text.TextUtils;
import android.view.View;
import android.view.inputmethod.CursorAnchorInfo;
import android.view.inputmethod.EditorBoundsInfo;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/**
 * Android's keyboard here is the one of the desktop. This input method draws nothing: it tells the
 * desktop which field of a program is typed into and where its text cursor is, so the keyboard of
 * the desktop comes up for it, and puts in the text no key gives (emoji, letters of other scripts).
 */
public final class TypingService extends InputMethodService {
    private static final String LATIN = "com.android.inputmethod.latin/.LatinIME";

    private static volatile TypingService sNow;

    private Handler asking;
    private EditorInfo field;
    private boolean shown;
    private float[] caret = {-1, -1, 0};
    /** Where the field itself is, if the program tells. */
    private RectF place;

    /** The person may have chosen another input method: that one stays. */
    static void prepare(Context context) {
        String me = new ComponentName(context, TypingService.class).flattenToShortString();
        String now = Settings.Secure.getString(context.getContentResolver(),
                Settings.Secure.DEFAULT_INPUT_METHOD);
        String on = Settings.Secure.getString(context.getContentResolver(),
                Settings.Secure.ENABLED_INPUT_METHODS);
        if (on == null || !(":" + on + ":").contains(":" + me + ":")) {
            Settings.Secure.putString(context.getContentResolver(),
                    Settings.Secure.ENABLED_INPUT_METHODS,
                    TextUtils.isEmpty(on) ? me : on + ":" + me);
        }
        if (TextUtils.isEmpty(now) || now.equals(LATIN)) {
            Settings.Secure.putString(context.getContentResolver(),
                    Settings.Secure.DEFAULT_INPUT_METHOD, me);
        }
        // Until the first click of a mouse: a program may ask before anything was touched.
        Settings.Secure.putInt(context.getContentResolver(),
                Settings.Secure.SHOW_IME_WITH_HARD_KEYBOARD, 1);
    }

    /** Text from the keyboard of the desktop. */
    static void type(String text) {
        TypingService s = sNow;
        InputConnection c = s == null ? null : s.getCurrentInputConnection();
        if (c != null) c.commitText(text, 1);
    }

    /**
     * A finger tapped a window at x, y. Android passes a program's request for the keyboard on only
     * once, until the keyboard has gone away again, and it never sees ours come or go: a field
     * that already has the cursor (Chrome puts it into the address bar by itself) would stay
     * without a keyboard however often it is tapped.
     */
    static void tapped(float x, float y) {
        TypingService s = sNow;
        if (s == null) return;
        // By then a tap into another field or window has moved the cursor there.
        s.getMainThreadHandler().postDelayed(() -> {
            if (sNow != s || s.field == null || s.place == null || !s.place.contains(x, y)) return;
            s.shown = true;
            s.tell(true);
        }, 150);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        HandlerThread t = new HandlerThread("typing");
        t.start();
        asking = new Handler(t.getLooper());
        sNow = this;
    }

    @Override
    public void onDestroy() {
        sNow = null;
        asking.getLooper().quitSafely();
        super.onDestroy();
    }

    @Override
    public View onCreateInputView() {
        return null;
    }

    @Override
    public boolean onEvaluateInputViewShown() {
        super.onEvaluateInputViewShown();
        return false;
    }

    @Override
    public boolean onEvaluateFullscreenMode() {
        return false;
    }

    @Override
    public AbstractInputMethodImpl onCreateInputMethodInterface() {
        return new InputMethodImpl() {
            @Override
            public void hideSoftInput(int flags, ResultReceiver receiver) {
                super.hideSoftInput(flags, receiver);
                shown = false;
                tell(false);
            }
        };
    }

    /** The program asks for a keyboard: a field was tapped. */
    @Override
    public boolean onShowInputRequested(int flags, boolean configChange) {
        shown = true;
        tell(true);
        return false;
    }

    @Override
    public void onStartInput(EditorInfo info, boolean restarting) {
        field = info;
        if (!restarting) {
            shown = false;
            caret = new float[] {-1, -1, 0};
            place = null;
        }
        InputConnection c = getCurrentInputConnection();
        if (c != null && info.inputType != InputType.TYPE_NULL) {
            asking.post(() -> c.requestCursorUpdates(
                    InputConnection.CURSOR_UPDATE_IMMEDIATE | InputConnection.CURSOR_UPDATE_MONITOR));
        }
        tell(false);
        capitals(info.initialCapsMode != 0);
    }

    @Override
    public void onFinishInput() {
        field = null;
        place = null;
        shown = false;
        tell(false);
    }

    @Override
    public void onUpdateSelection(int oldStart, int oldEnd, int start, int end, int from, int to) {
        super.onUpdateSelection(oldStart, oldEnd, start, end, from, to);
        InputConnection c = getCurrentInputConnection();
        EditorInfo f = field;
        if (c == null || f == null || kind(f) != 1) return;
        asking.post(() -> capitals(c.getCursorCapsMode(f.inputType) != 0));
    }

    @Override
    public void onUpdateCursorAnchorInfo(CursorAnchorInfo info) {
        Matrix m = info.getMatrix();
        EditorBoundsInfo bounds = info.getEditorBoundsInfo();
        if (m != null && bounds != null && bounds.getEditorBounds() != null) {
            RectF all = new RectF(bounds.getEditorBounds());
            m.mapRect(all);
            place = all;
        }
        float[] p = {
            info.getInsertionMarkerHorizontal(), info.getInsertionMarkerTop(),
            info.getInsertionMarkerHorizontal(), info.getInsertionMarkerBottom(),
        };
        if (m == null || Float.isNaN(p[0]) || Float.isNaN(p[1]) || Float.isNaN(p[3])) return;
        m.mapPoints(p);
        caret = new float[] {p[0], p[1], Math.max(1, p[3] - p[1])};
        tell(false);
    }

    /** 0 none, 1 sentences, 2 names and addresses, 3 digits, 4 a password, 5 keys as they are. */
    private static int kind(EditorInfo f) {
        int type = f.inputType;
        int variation = type & InputType.TYPE_MASK_VARIATION;
        switch (type & InputType.TYPE_MASK_CLASS) {
            case InputType.TYPE_CLASS_NUMBER:
            case InputType.TYPE_CLASS_PHONE:
            case InputType.TYPE_CLASS_DATETIME:
                return 3;
            case InputType.TYPE_CLASS_TEXT:
                break;
            default:
                return 5;
        }
        switch (variation) {
            case InputType.TYPE_TEXT_VARIATION_PASSWORD:
            case InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD:
                return 4;
            case InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD:
            case InputType.TYPE_TEXT_VARIATION_URI:
            case InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS:
            case InputType.TYPE_TEXT_VARIATION_WEB_EMAIL_ADDRESS:
                return 2;
            default:
                return (type & InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS) != 0 ? 2 : 1;
        }
    }

    private void tell(boolean asked) {
        EditorInfo f = field;
        int kind = f == null ? 0 : kind(f);
        // A program that draws its own text names no type; it is a field once it asks for keys.
        if (kind == 5 && !shown) kind = 0;
        Windows.get(this).field(kind, asked, caret[0], caret[1], caret[2]);
    }

    private void capitals(boolean on) {
        Windows.get(this).capitals(on);
    }
}
