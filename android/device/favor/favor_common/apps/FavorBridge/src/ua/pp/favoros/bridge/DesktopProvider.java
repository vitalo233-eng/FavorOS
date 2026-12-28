package ua.pp.favoros.bridge;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;

import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Lets the parts of Android that ask the person something (permissions, installs, files) do it in
 * windows of the desktop. A call returns when the person has answered.
 */
public class DesktopProvider extends ContentProvider {
    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public Bundle call(String method, String arg, Bundle extras) {
        String caller = getCallingPackage();
        if (!mayAsk(caller)) throw new SecurityException("not for " + caller);
        long identity = Binder.clearCallingIdentity();
        Bundle out = new Bundle();
        try {
            // Questions of one part do not change the windows of another.
            String id = caller + "/" + arg;
            JSONObject data = switch (method) {
                case "ask" -> Desktop.ask(id, new JSONObject(extras.getString("spec")));
                case "close" -> {
                    Desktop.close(id);
                    yield new JSONObject();
                }
                case "pick" -> Desktop.pick(new JSONObject(extras.getString("spec")));
                default -> throw new IllegalArgumentException(method);
            };
            if (data != null) {
                out.putString("answer", data.optString("answer", ""));
                out.putString("choice", data.optString("choice", ""));
                JSONArray documents = data.optJSONArray("documents");
                if (documents != null) {
                    String[] ids = new String[documents.length()];
                    for (int i = 0; i < ids.length; i++) ids[i] = documents.getString(i);
                    out.putStringArray("documents", ids);
                }
                out.putBoolean("ok", true);
            }
        } catch (org.json.JSONException e) {
            throw new IllegalArgumentException(e);
        } finally {
            Binder.restoreCallingIdentity(identity);
        }
        return out;
    }

    private boolean mayAsk(String caller) {
        if (caller == null) return false;
        PackageManager pm = getContext().getPackageManager();
        boolean known = caller.equals(pm.getPermissionControllerPackageName())
                || caller.equals("com.android.packageinstaller")
                || caller.equals("com.android.documentsui");
        if (!known) return false;
        try {
            return (pm.getApplicationInfo(caller, 0).flags & ApplicationInfo.FLAG_SYSTEM) != 0;
        } catch (PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    @Override
    public Cursor query(Uri u, String[] p, String s, String[] a, String o) {
        return null;
    }

    @Override
    public String getType(Uri u) {
        return null;
    }

    @Override
    public Uri insert(Uri u, ContentValues v) {
        return null;
    }

    @Override
    public int delete(Uri u, String s, String[] a) {
        return 0;
    }

    @Override
    public int update(Uri u, ContentValues v, String s, String[] a) {
        return 0;
    }
}
