package ua.pp.favoros.bridge;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import android.util.Base64;

import org.json.JSONException;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.util.Locale;

/** Windows of the desktop that ask the person something. */
final class Desktop {
    private static final int ICON = 192;

    private Desktop() {}

    /** Shows the question and waits; `null` when the desktop does not answer. */
    static JSONObject ask(String id, JSONObject spec) throws JSONException {
        return data(FavorBridgeService.sendRpc(new JSONObject().put("type", "ask").put("id", id).put("spec", spec)));
    }

    static void close(String id) throws JSONException {
        FavorBridgeService.sendRpc(new JSONObject().put("type", "ask_close").put("id", id));
    }

    static JSONObject pick(JSONObject spec) throws JSONException {
        return data(FavorBridgeService.sendRpc(spec.put("type", "pick_file")));
    }

    private static JSONObject data(JSONObject reply) {
        return reply != null && reply.optBoolean("ok", false) ? reply.optJSONObject("data") : null;
    }

    static JSONObject button(String key, CharSequence label, boolean primary) throws JSONException {
        return new JSONObject().put("key", key).put("label", label.toString()).put("primary", primary);
    }

    /** PNG in base64. */
    static String png(Drawable d) {
        if (d == null) return "";
        Bitmap b = Bitmap.createBitmap(ICON, ICON, Bitmap.Config.ARGB_8888);
        d.setBounds(0, 0, ICON, ICON);
        d.draw(new Canvas(b));
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        b.compress(Bitmap.CompressFormat.PNG, 100, out);
        b.recycle();
        return Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP);
    }

    static String text(String ru, String en, String uk) {
        return switch (Locale.getDefault().getLanguage()) {
            case "ru" -> ru;
            case "uk" -> uk;
            default -> en;
        };
    }
}
