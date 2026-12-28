package ua.pp.favoros.bridge;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.os.Process;

import org.json.JSONException;
import org.json.JSONObject;

import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/** The camera, the microphone and the location in the settings of the desktop: Android's own rules. */
final class Permissions {
    private Permissions() {}

    private static String[] of(String kind) {
        switch (kind) {
            case "camera":
                return new String[] {Manifest.permission.CAMERA};
            case "microphone":
                return new String[] {Manifest.permission.RECORD_AUDIO};
            case "location":
                return new String[] {Manifest.permission.ACCESS_COARSE_LOCATION,
                        Manifest.permission.ACCESS_FINE_LOCATION};
            default:
                throw new IllegalArgumentException(kind);
        }
    }

    private static List<String> asked(PackageManager pm, String program) throws PackageManager.NameNotFoundException {
        PackageInfo pi = pm.getPackageInfo(program, PackageManager.GET_PERMISSIONS);
        return pi.requestedPermissions == null ? Collections.emptyList() : Arrays.asList(pi.requestedPermissions);
    }

    /** `ask`: Android asks the next time; `deny`: it does not ask any more. */
    static void set(Context context, String program, String kind, String decision)
            throws PackageManager.NameNotFoundException {
        PackageManager pm = context.getPackageManager();
        List<String> asked = asked(pm, program);
        int answers = PackageManager.FLAG_PERMISSION_USER_SET | PackageManager.FLAG_PERMISSION_USER_FIXED
                | PackageManager.FLAG_PERMISSION_ONE_TIME;
        for (String permission : of(kind)) {
            if (!asked.contains(permission)) continue;
            int flags = 0;
            if (decision.equals("allow")) {
                pm.grantRuntimePermission(program, permission, Process.myUserHandle());
                flags = PackageManager.FLAG_PERMISSION_USER_SET;
            } else {
                pm.revokeRuntimePermission(program, permission, Process.myUserHandle());
                if (decision.equals("deny")) {
                    flags = PackageManager.FLAG_PERMISSION_USER_SET | PackageManager.FLAG_PERMISSION_USER_FIXED;
                }
            }
            pm.updatePermissionFlags(permission, program, answers, flags, Process.myUserHandle());
        }
    }

    static JSONObject state(PackageManager pm, String program)
            throws PackageManager.NameNotFoundException, JSONException {
        List<String> asked = asked(pm, program);
        JSONObject out = new JSONObject();
        for (String kind : new String[] {"camera", "microphone", "location"}) {
            String now = "none";
            for (String permission : of(kind)) {
                if (!asked.contains(permission)) continue;
                if (pm.checkPermission(permission, program) == PackageManager.PERMISSION_GRANTED) {
                    now = "allow";
                    break;
                }
                int flags = pm.getPermissionFlags(permission, program, Process.myUserHandle());
                now = (flags & PackageManager.FLAG_PERMISSION_USER_FIXED) != 0 ? "deny" : "ask";
            }
            out.put(kind, now);
        }
        return out;
    }
}
