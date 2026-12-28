package ua.pp.favoros.bridge;

import android.Manifest;
import android.app.Activity;
import android.app.AppOpsManager;
import android.app.NotificationManager;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.net.Uri;
import android.os.Bundle;
import android.os.PowerExemptionManager;
import android.provider.Settings;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.List;

/**
 * Access Android gives on pages of its settings (all files, over other windows, installs, exact
 * alarms…): the program asks for it, the person answers in a window of the desktop. What cannot
 * be told in one question goes on to the settings.
 */
public class AccessActivity extends Activity {
    private static final String TAG = "FavorAccess";
    private static final String BATTERY = "battery";
    private static final String LISTENER = "listener";

    /**
     * `what`: the operation, or one of the names above. `perUid`: Android keeps it for the whole
     * uid. `permission`: a program that does not name it in its manifest cannot have the access.
     */
    private record Access(String what, boolean perUid, String permission, String glyph, String question, String detail) {}

    private String question;

    private static Access accessOf(String action) {
        return switch (action == null ? "" : action) {
            case Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION ->
                new Access(AppOpsManager.OPSTR_MANAGE_EXTERNAL_STORAGE, true, Manifest.permission.MANAGE_EXTERNAL_STORAGE, "folder",
                    Desktop.text("Разрешить программе «%s» доступ ко всем файлам?", "Allow %s to access all files?", "Дозволити програмі «%s» доступ до всіх файлів?"),
                    Desktop.text("Программа сможет читать, менять и удалять файлы в папках, общих с Android.",
                        "It will be able to read, change and delete files in the folders shared with Android.",
                        "Програма зможе читати, змінювати й видаляти файли в теках, спільних з Android."));
            case Settings.ACTION_MANAGE_OVERLAY_PERMISSION ->
                new Access(AppOpsManager.OPSTR_SYSTEM_ALERT_WINDOW, false, Manifest.permission.SYSTEM_ALERT_WINDOW, "copy",
                    Desktop.text("Разрешить программе «%s» показываться поверх других программ Android?", "Allow %s to show over other Android programs?",
                        "Дозволити програмі «%s» показуватися поверх інших програм Android?"),
                    "");
            case Settings.ACTION_MANAGE_WRITE_SETTINGS ->
                new Access(AppOpsManager.OPSTR_WRITE_SETTINGS, false, Manifest.permission.WRITE_SETTINGS, "shield",
                    Desktop.text("Разрешить программе «%s» менять настройки Android?", "Allow %s to change Android settings?",
                        "Дозволити програмі «%s» змінювати налаштування Android?"),
                    "");
            case Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES ->
                new Access(AppOpsManager.OPSTR_REQUEST_INSTALL_PACKAGES, false, Manifest.permission.REQUEST_INSTALL_PACKAGES, "download",
                    Desktop.text("Разрешить программе «%s» устанавливать программы?", "Allow %s to install programs?", "Дозволити програмі «%s» встановлювати програми?"),
                    Desktop.text("Перед каждой установкой FavorOS всё равно спросит вас.", "FavorOS will still ask you before every install.",
                        "Перед кожним встановленням FavorOS однаково запитає вас."));
            case Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM ->
                new Access(AppOpsManager.OPSTR_SCHEDULE_EXACT_ALARM, true, Manifest.permission.SCHEDULE_EXACT_ALARM, "notifications",
                    Desktop.text("Разрешить программе «%s» ставить будильники и напоминания?", "Allow %s to set alarms and reminders?",
                        "Дозволити програмі «%s» ставити будильники й нагадування?"),
                    "");
            case Settings.ACTION_REQUEST_MANAGE_MEDIA ->
                new Access(AppOpsManager.OPSTR_MANAGE_MEDIA, true, Manifest.permission.MANAGE_MEDIA, "pictures",
                    Desktop.text("Разрешить программе «%s» менять и удалять фото и видео без вопроса?", "Allow %s to change and delete photos and videos without asking?",
                        "Дозволити програмі «%s» змінювати й видаляти фото та відео без запитань?"),
                    "");
            case Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT ->
                new Access(AppOpsManager.OPSTR_USE_FULL_SCREEN_INTENT, true, Manifest.permission.USE_FULL_SCREEN_INTENT, "notifications",
                    Desktop.text("Разрешить программе «%s» показывать уведомления на весь экран?", "Allow %s to show notifications on the whole screen?",
                        "Дозволити програмі «%s» показувати сповіщення на весь екран?"),
                    "");
            case Settings.ACTION_USAGE_ACCESS_SETTINGS ->
                new Access(AppOpsManager.OPSTR_GET_USAGE_STATS, false, Manifest.permission.PACKAGE_USAGE_STATS, "activity",
                    Desktop.text("Разрешить программе «%s» видеть, какими программами Android вы пользуетесь?", "Allow %s to see which Android programs you use?",
                        "Дозволити програмі «%s» бачити, якими програмами Android ви користуєтеся?"),
                    "");
            case Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS ->
                new Access(BATTERY, false, Manifest.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, "activity",
                    Desktop.text("Разрешить программе «%s» всегда работать в фоне?", "Allow %s to always run in the background?", "Дозволити програмі «%s» завжди працювати у фоні?"),
                    Desktop.text("От батареи компьютер проработает меньше.", "The computer will last less on battery.", "Від батареї комп'ютер працюватиме менше."));
            case Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS ->
                new Access(LISTENER, false, null, "notifications",
                    Desktop.text("Разрешить программе «%s» читать уведомления всех программ Android?", "Allow %s to read the notifications of every Android program?",
                        "Дозволити програмі «%s» читати сповіщення всіх програм Android?"),
                    "");
            default -> null;
        };
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Access access = accessOf(getIntent().getAction());
        Uri data = getIntent().getData();
        // Without a name the program asks about itself.
        String program = data != null && "package".equals(data.getScheme()) ? data.getSchemeSpecificPart() : getLaunchedFromPackage();
        PackageInfo info = access == null || program == null ? null : info(program);
        if (info == null || !mayHave(access, info)) {
            settings();
            return;
        }
        question = "access-" + getTaskId() + "-" + System.identityHashCode(this);
        new Thread(() -> ask(access, info), "FavorAccess").start();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (question == null) return;
        String id = question;
        new Thread(() -> {
            try {
                Desktop.close(id);
            } catch (JSONException ignored) {
            }
        }).start();
    }

    private PackageInfo info(String program) {
        try {
            return getPackageManager().getPackageInfo(program, PackageManager.GET_PERMISSIONS | PackageManager.GET_SERVICES);
        } catch (PackageManager.NameNotFoundException e) {
            return null;
        }
    }

    private static boolean mayHave(Access access, PackageInfo info) {
        if (info.applicationInfo == null || info.applicationInfo.isSystemApp()) return false;
        if (access.what.equals(LISTENER)) return !listeners(info).isEmpty();
        if (info.requestedPermissions == null) return false;
        for (String p : info.requestedPermissions) {
            if (access.permission.equals(p)) return true;
        }
        return false;
    }

    private static List<ComponentName> listeners(PackageInfo info) {
        List<ComponentName> out = new ArrayList<>();
        if (info.services == null) return out;
        for (ServiceInfo s : info.services) {
            if (Manifest.permission.BIND_NOTIFICATION_LISTENER_SERVICE.equals(s.permission)) out.add(new ComponentName(s.packageName, s.name));
        }
        return out;
    }

    private void ask(Access access, PackageInfo info) {
        ApplicationInfo app = info.applicationInfo;
        JSONObject answer = null;
        try {
            PackageManager pm = getPackageManager();
            String title = String.format(access.question, app.loadLabel(pm));
            JSONObject spec = new JSONObject()
                    .put("title", Desktop.text("Доступ программы", "Program access", "Доступ програми"))
                    .put("message", title)
                    .put("detail", access.detail)
                    .put("icon", Desktop.png(app.loadIcon(pm)))
                    .put("glyph", access.glyph)
                    .put("buttons", new JSONArray()
                            .put(Desktop.button("allow", Desktop.text("Разрешить", "Allow", "Дозволити"), true))
                            .put(Desktop.button("deny", Desktop.text("Не разрешать", "Don't allow", "Не дозволяти"), false)));
            answer = Desktop.ask(question, spec);
        } catch (JSONException e) {
            Log.e(TAG, "no question", e);
        }
        if (answer == null) {
            // The desktop does not answer: the way Android has it.
            runOnUiThread(this::settings);
            return;
        }
        String key = answer.optString("answer", "");
        boolean allow = key.equals("allow");
        // A closed window changes nothing.
        if (allow || key.equals("deny")) {
            try {
                set(access, info, allow);
            } catch (RuntimeException e) {
                Log.e(TAG, access.what + " for " + info.packageName, e);
                allow = false;
            }
        }
        int result = allow ? RESULT_OK : RESULT_CANCELED;
        runOnUiThread(() -> {
            setResult(result);
            finish();
        });
    }

    private void set(Access access, PackageInfo info, boolean allow) {
        switch (access.what) {
            case BATTERY -> {
                PowerExemptionManager power = getSystemService(PowerExemptionManager.class);
                if (allow) power.addToPermanentAllowList(info.packageName);
                else power.removeFromPermanentAllowList(info.packageName);
            }
            case LISTENER -> {
                NotificationManager notifications = getSystemService(NotificationManager.class);
                for (ComponentName c : listeners(info)) notifications.setNotificationListenerAccessGranted(c, allow);
            }
            default -> {
                AppOpsManager ops = getSystemService(AppOpsManager.class);
                int mode = allow ? AppOpsManager.MODE_ALLOWED : AppOpsManager.MODE_ERRORED;
                if (access.perUid) ops.setUidMode(access.what, info.applicationInfo.uid, mode);
                else ops.setMode(access.what, info.applicationInfo.uid, info.packageName, mode);
            }
        }
    }

    /** The page of Android's settings, with the answer going to the one that asked. */
    private void settings() {
        if (isFinishing() || isDestroyed()) return;
        Intent intent = new Intent(getIntent()).setComponent(null).setPackage("com.android.settings");
        if ((intent.getFlags() & Intent.FLAG_ACTIVITY_NEW_TASK) == 0) intent.addFlags(Intent.FLAG_ACTIVITY_FORWARD_RESULT);
        try {
            startActivity(intent);
        } catch (RuntimeException e) {
            Log.e(TAG, "no page for " + intent.getAction(), e);
        }
        finish();
    }
}
