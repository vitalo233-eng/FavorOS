package ua.pp.favoros.bridge;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.Process;

/** The door for `favor-droid` (root): `content call --method open --extra package:s:…`. */
public class WindowsProvider extends ContentProvider {
    @Override
    public boolean onCreate() {
        Windows.get(getContext()).start();
        return true;
    }

    @Override
    public Bundle call(String method, String arg, Bundle extras) {
        int uid = Binder.getCallingUid();
        if (uid != Process.ROOT_UID && uid != Process.SYSTEM_UID) {
            throw new SecurityException("uid " + uid);
        }
        long id = Binder.clearCallingIdentity();
        Bundle out = new Bundle();
        try {
            Windows w = Windows.get(getContext());
            if (extras == null) extras = Bundle.EMPTY;
            switch (method) {
                case "open":
                    w.open(text(extras, "package"), text(extras, "uri"), text(extras, "token"));
                    break;
                case "close":
                    w.closeProgram(text(extras, "package"));
                    break;
                case "permission":
                    Permissions.set(getContext(), text(extras, "package"), text(extras, "kind"), text(extras, "decision"));
                    break;
                case "notification_open":
                    FavorBridgeService.openNotification(text(extras, "key"));
                    break;
                case "notification_dismiss":
                    FavorBridgeService.dismissNotification(text(extras, "key"));
                    break;
                case "list":
                    out.putString("windows", w.list());
                    break;
                default:
                    throw new IllegalArgumentException(method);
            }
            out.putString("result", "ok");
        } catch (Exception e) {
            out.putString("result", "error: " + e.getMessage());
        } finally {
            Binder.restoreCallingIdentity(id);
        }
        return out;
    }

    /** Values come percent-encoded: `content` takes them apart at colons. */
    private static String text(Bundle extras, String key) {
        String v = extras.getString(key);
        return v == null ? null : Uri.decode(v);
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
