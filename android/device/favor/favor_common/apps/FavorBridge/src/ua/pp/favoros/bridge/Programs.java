package ua.pp.favoros.bridge;

import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.FeatureInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Path;
import android.graphics.drawable.AdaptiveIconDrawable;
import android.graphics.drawable.Drawable;
import android.util.Base64;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;

/** Tells the desktop which programs Android has, so that its menu shows them with their icons. */
final class Programs {
    private static final String TAG = "FavorPrograms";
    private static final int SIZE = 192;

    private Programs() {}

    static synchronized void sendAll(Context context) {
        PackageManager pm = context.getPackageManager();
        JSONArray known = new JSONArray();
        for (ApplicationInfo ai : pm.getInstalledApplications(0)) {
            if (sendOne(context, pm, ai)) known.put(ai.packageName);
        }
        try {
            // Whatever the menu still has besides these was removed while nobody was listening.
            FavorBridgeService.sendRpc(new JSONObject().put("type", "packages_known").put("packages", known));
        } catch (Exception e) {
            Log.w(TAG, "list", e);
        }
    }

    static synchronized void send(Context context, String program) {
        PackageManager pm = context.getPackageManager();
        try {
            sendOne(context, pm, pm.getApplicationInfo(program, 0));
        } catch (PackageManager.NameNotFoundException e) {
            sendRemoved(program);
        }
    }

    static void sendRemoved(String program) {
        try {
            FavorBridgeService.sendRpc(new JSONObject().put("type", "package_changed")
                    .put("package", program).put("installed", false));
        } catch (Exception e) {
            Log.w(TAG, program, e);
        }
    }

    private static boolean sendOne(Context context, PackageManager pm, ApplicationInfo ai) {
        boolean system = (ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0;
        // The same question `Windows.open` asks: what it opens belongs to the menu.
        boolean opens = pm.getLaunchIntentForPackage(ai.packageName) != null
                || pm.getLeanbackLaunchIntentForPackage(ai.packageName) != null;
        if (system && !opens) return false;
        try {
            PackageInfo pi = pm.getPackageInfo(ai.packageName, PackageManager.GET_CONFIGURATIONS);
            JSONObject msg = new JSONObject().put("type", "package_changed")
                    .put("package", ai.packageName).put("installed", true)
                    .put("label", pm.getApplicationLabel(ai).toString())
                    .put("version", pi.versionName == null ? "" : pi.versionName)
                    .put("version_code", pi.getLongVersionCode())
                    // Android's own programs get a name and an icon for their windows, not a menu entry.
                    .put("hidden", system || !opens)
                    .put("game", game(context, ai, pi))
                    .put("permissions", Permissions.state(pm, ai.packageName))
                    .put("icon", icon(pm.getApplicationIcon(ai)));
            FavorBridgeService.sendRpc(msg);
            return true;
        } catch (Exception e) {
            Log.w(TAG, ai.packageName, e);
            return true;
        }
    }

    /** Only what a program says about itself. */
    static boolean isGame(Context context, String program) {
        try {
            return saysGame(context.getPackageManager().getApplicationInfo(program, 0));
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    private static boolean saysGame(ApplicationInfo ai) {
        return ai.category == ApplicationInfo.CATEGORY_GAME || (ai.flags & ApplicationInfo.FLAG_IS_GAME) != 0;
    }

    /** A game, or another program that cannot do without 3D: the desktop gives it the stronger card. */
    private static boolean game(Context context, ApplicationInfo ai, PackageInfo pi) {
        if (saysGame(ai)) return true;
        if (pi.reqFeatures != null) {
            for (FeatureInfo f : pi.reqFeatures) {
                if ((f.flags & FeatureInfo.FLAG_REQUIRED) == 0) continue;
                if (f.name == null ? f.reqGlEsVersion >= 0x30000 : f.name.startsWith("android.hardware.vulkan.")) return true;
            }
        }
        return Engines.has(context, ai, pi);
    }

    /** A PNG in base64; icons made of two layers get the rounded square of the desktop. */
    private static String icon(Drawable d) {
        Bitmap bitmap = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(bitmap);
        if (d instanceof AdaptiveIconDrawable) {
            AdaptiveIconDrawable layers = (AdaptiveIconDrawable) d;
            // Around the visible part each layer has a quarter more on every side.
            int over = Math.round(SIZE * AdaptiveIconDrawable.getExtraInsetFraction());
            Path shape = new Path();
            shape.addRoundRect(0, 0, SIZE, SIZE, SIZE * 0.23f, SIZE * 0.23f, Path.Direction.CW);
            canvas.clipPath(shape);
            for (Drawable layer : new Drawable[] {layers.getBackground(), layers.getForeground()}) {
                if (layer == null) continue;
                layer.setBounds(-over, -over, SIZE + over, SIZE + over);
                layer.draw(canvas);
            }
        } else {
            d.setBounds(0, 0, SIZE, SIZE);
            d.draw(canvas);
        }
        ByteArrayOutputStream png = new ByteArrayOutputStream();
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, png);
        bitmap.recycle();
        return Base64.encodeToString(png.toByteArray(), Base64.NO_WRAP);
    }
}
