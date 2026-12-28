package ua.pp.favoros.bridge;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;

import org.json.JSONObject;

/**
 * Tells the host `favor-droid` that Android has started, and keeps the menu of the desktop in step
 * with the programs installed inside Android, a store's included.
 */
public class BootAndPackageReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null || intent.getAction() == null) return;
        Uri data = intent.getData();
        String program = data == null ? null : data.getSchemeSpecificPart();
        switch (intent.getAction()) {
            case Intent.ACTION_BOOT_COMPLETED:
                new Thread(() -> {
                    try {
                        FavorBridgeService.sendRpc(new JSONObject().put("type", "boot_completed"));
                    } catch (Exception ignored) {
                    }
                    Programs.sendAll(context);
                }).start();
                break;
            case Intent.ACTION_LOCALE_CHANGED:
                new Thread(() -> Programs.sendAll(context)).start();
                break;
            case Intent.ACTION_PACKAGE_ADDED:
                if (program != null) new Thread(() -> Programs.send(context, program)).start();
                break;
            case Intent.ACTION_PACKAGE_REMOVED:
                // An update removes the old version first.
                if (program != null && !intent.getBooleanExtra(Intent.EXTRA_REPLACING, false)) {
                    new Thread(() -> Programs.sendRemoved(program)).start();
                }
                break;
        }
    }
}
