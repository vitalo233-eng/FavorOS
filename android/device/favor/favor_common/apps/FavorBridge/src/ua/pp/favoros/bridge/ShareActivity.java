package ua.pp.favoros.bridge;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.UriGrantsManager;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ComponentName;
import android.content.ContentProvider;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Parcelable;
import android.os.Process;
import android.os.RemoteException;
import android.os.UserHandle;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * "Share" and "Open with": Android names this activity in place of its own chooser
 * (config_chooserActivity, config_customResolverActivity), the person chooses in a window of the
 * desktop, and the program starts with the rights of the one that asked.
 */
public class ShareActivity extends Activity {
    private static final String TAG = "FavorShare";
    /** More of them do not fit a window. */
    private static final int MAX_TARGETS = 60;

    private final List<Intent> targets = new ArrayList<>();
    private String question;
    private boolean chooser;
    private Intent target;
    private int caller;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Intent intent = getIntent();
        chooser = Intent.ACTION_CHOOSER.equals(intent.getAction());
        target = chooser ? intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class) : new Intent(intent);
        caller = getLaunchedFromUid();
        if (target == null || caller < 0) {
            finish();
            return;
        }
        if (!chooser) {
            target.setComponent(null);
            target.setFlags(target.getFlags() & ~Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS);
        }
        question = "share-" + getTaskId() + "-" + System.identityHashCode(this);
        new Thread(this::choose, "FavorShare").start();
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

    private void choose() {
        try {
            JSONArray cells = new JSONArray();
            collect(cells);
            boolean send = Intent.ACTION_SEND.equals(target.getAction()) || Intent.ACTION_SEND_MULTIPLE.equals(target.getAction());
            Uri web = !chooser && Intent.ACTION_VIEW.equals(target.getAction()) && isWeb(target.getData()) ? target.getData() : null;
            CharSequence text = send ? target.getCharSequenceExtra(Intent.EXTRA_TEXT) : null;
            List<Uri> files = send ? readable(streams()) : List.of();
            // One program and nothing else to offer: no question.
            if (!chooser && web == null && targets.size() == 1) {
                runOnUiThread(() -> open(0));
                return;
            }
            JSONArray all = new JSONArray();
            if (web != null) all.put(cell("web", Desktop.text("Браузер FavorOS", "FavorOS browser", "Браузер FavorOS"), "globe"));
            if (text != null) all.put(cell("copy", Desktop.text("Копировать", "Copy", "Копіювати"), "copy"));
            if (!files.isEmpty()) all.put(cell("save", Desktop.text("В Загрузки", "To Downloads", "До Завантажень"), "download"));
            for (int i = 0; i < cells.length(); i++) all.put(cells.get(i));

            JSONObject spec = new JSONObject()
                    .put("glyph", send ? "share" : "")
                    .put("buttons", new JSONArray().put(Desktop.button("", getText(android.R.string.cancel), false)));
            CharSequence title = chooser ? getIntent().getCharSequenceExtra(Intent.EXTRA_TITLE) : null;
            if (title == null || title.length() == 0) {
                title = send ? Desktop.text("Поделиться", "Share", "Поділитися") : Desktop.text("Открыть с помощью", "Open with", "Відкрити за допомогою");
            }
            spec.put("title", title.toString()).put("message", title.toString());
            if (all.length() == 0) {
                spec.put("detail", Desktop.text("Нет программы Android, которая это умеет.", "No Android program can do this.", "Немає програми Android, яка це вміє."));
            } else {
                spec.put("targets", all);
                if (text != null) spec.put("detail", shorten(text));
            }
            JSONObject answer = Desktop.ask(question, spec);
            String key = answer == null ? "" : answer.optString("answer", "");
            switch (key) {
                case "" -> { }
                case "web" -> FavorBridgeService.sendRpc(new JSONObject().put("type", "open_host_uri").put("uri", web.toString()));
                case "copy" -> getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText(null, text));
                case "save" -> save(files);
                default -> {
                    int i = Integer.parseInt(key);
                    if (i >= 0 && i < targets.size()) {
                        runOnUiThread(() -> open(i));
                        return;
                    }
                }
            }
        } catch (JSONException | RuntimeException e) {
            Log.e(TAG, "no choice", e);
        }
        runOnUiThread(() -> {
            setResult(RESULT_CANCELED);
            finish();
        });
    }

    private static JSONObject cell(String key, String label, String glyph) throws JSONException {
        return new JSONObject().put("key", key).put("label", label).put("glyph", glyph);
    }

    private static String shorten(CharSequence text) {
        String s = text.toString().strip();
        return s.length() <= 160 ? s : s.substring(0, s.offsetByCodePoints(0, s.codePointCount(0, 160))) + "…";
    }

    private static boolean isWeb(Uri uri) {
        return uri != null && ("http".equalsIgnoreCase(uri.getScheme()) || "https".equalsIgnoreCase(uri.getScheme()));
    }

    /** Programs that can take it, as the one that asks sees them. */
    private void collect(JSONArray cells) throws JSONException {
        PackageManager pm = getPackageManager();
        Set<ComponentName> seen = new HashSet<>();
        if (chooser) {
            Parcelable[] excluded = getIntent().getParcelableArrayExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, ComponentName.class);
            if (excluded != null) for (Parcelable p : excluded) seen.add((ComponentName) p);
            Intent[] first = getIntent().getParcelableArrayExtra(Intent.EXTRA_INITIAL_INTENTS, Intent.class);
            if (first != null) {
                for (Intent i : first) {
                    ResolveInfo r = i == null ? null : pm.resolveActivity(i, PackageManager.MATCH_DEFAULT_ONLY);
                    if (r != null) add(cells, seen, r, new Intent(i));
                }
            }
        }
        for (ResolveInfo r : pm.queryIntentActivities(target, PackageManager.MATCH_DEFAULT_ONLY)) add(cells, seen, r, new Intent(target));
    }

    private void add(JSONArray cells, Set<ComponentName> seen, ResolveInfo r, Intent intent) throws JSONException {
        ActivityInfo a = r.activityInfo;
        ComponentName name = new ComponentName(a.packageName, a.name);
        if (targets.size() >= MAX_TARGETS || a.packageName.equals(getPackageName()) || a.packageName.equals("android")) return;
        if (ActivityManager.checkComponentPermission(a.permission, caller, a.applicationInfo.uid, a.exported) != PackageManager.PERMISSION_GRANTED) return;
        if (!seen.add(name)) return;
        PackageManager pm = getPackageManager();
        cells.put(new JSONObject()
                .put("key", Integer.toString(targets.size()))
                .put("label", r.loadLabel(pm).toString())
                .put("icon", Desktop.png(r.loadIcon(pm))));
        targets.add(intent.setComponent(name));
    }

    private void open(int index) {
        if (isDestroyed()) return;
        Intent intent = targets.get(index);
        if (chooser && (Intent.ACTION_SEND.equals(intent.getAction()) || Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction()))) {
            // A window of its own next to the one that shares.
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_DOCUMENT | Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
        } else if ((intent.getFlags() & Intent.FLAG_ACTIVITY_NEW_TASK) == 0) {
            // The answer goes to the one that asked.
            intent.addFlags(Intent.FLAG_ACTIVITY_FORWARD_RESULT | Intent.FLAG_ACTIVITY_PREVIOUS_IS_TOP);
        }
        try {
            startActivityAsCaller(intent, null, false, getUserId());
            tellChosen(intent.getComponent());
        } catch (RuntimeException e) {
            Log.e(TAG, "cannot open " + intent.getComponent(), e);
        }
        finish();
    }

    private void tellChosen(ComponentName name) {
        IntentSender to = chooser ? getIntent().getParcelableExtra(Intent.EXTRA_CHOSEN_COMPONENT_INTENT_SENDER, IntentSender.class) : null;
        if (to == null) return;
        try {
            to.sendIntent(this, RESULT_OK, new Intent().putExtra(Intent.EXTRA_CHOSEN_COMPONENT, name), null, null);
        } catch (IntentSender.SendIntentException e) {
            Log.w(TAG, "nobody to tell what was chosen");
        }
    }

    private List<Uri> streams() {
        List<Uri> many = Intent.ACTION_SEND_MULTIPLE.equals(target.getAction())
                ? target.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri.class) : null;
        if (many != null) return many;
        Uri one = target.getParcelableExtra(Intent.EXTRA_STREAM, Uri.class);
        return one == null ? List.of() : List.of(one);
    }

    /** This activity may read everything: only what the one that asks may read is taken. */
    private List<Uri> readable(List<Uri> uris) {
        List<Uri> out = new ArrayList<>();
        for (Uri u : uris) {
            if (u != null && ContentResolver.SCHEME_CONTENT.equals(u.getScheme()) && mayPassOn(u)) out.add(u);
        }
        return out;
    }

    /** May the one that asks give this file to others: its own one, or one it was let to read. */
    private boolean mayPassOn(Uri uri) {
        if (UserHandle.getAppId(caller) < Process.FIRST_APPLICATION_UID) return false;
        try {
            UriGrantsManager.getService().checkGrantUriPermission_ignoreNonSystem(caller, null,
                    ContentProvider.getUriWithoutUserId(uri), Intent.FLAG_GRANT_READ_URI_PERMISSION,
                    ContentProvider.getUserIdFromUri(uri, getUserId()));
            return true;
        } catch (RemoteException | SecurityException e) {
            Log.i(TAG, "not to be saved: " + e.getMessage());
            return false;
        }
    }

    private void save(List<Uri> files) {
        ContentResolver cr = getContentResolver();
        for (Uri from : files) {
            Uri to = null;
            try {
                ContentValues v = new ContentValues();
                v.put(MediaStore.MediaColumns.DISPLAY_NAME, name(from));
                v.put(MediaStore.MediaColumns.MIME_TYPE, cr.getType(from));
                to = cr.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, v);
                try (InputStream in = cr.openInputStream(from); OutputStream out = cr.openOutputStream(to)) {
                    in.transferTo(out);
                }
            } catch (java.io.IOException | RuntimeException e) {
                Log.e(TAG, "cannot save " + from.getAuthority(), e);
                if (to != null) cr.delete(to, null, null);
            }
        }
    }

    private String name(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst() && c.getString(0) != null) return c.getString(0).replace('/', '_');
        }
        return "file";
    }
}
