package ua.pp.favoros.bridge;

import android.app.ActivityOptions;
import android.app.Notification;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationManager;
import android.location.provider.ProviderProperties;
import android.location.provider.ProviderRequest;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.os.SystemClock;
import android.os.WorkSource;
import android.service.notification.NotificationListenerService;
import android.service.notification.StatusBarNotification;
import android.util.Log;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.nio.charset.StandardCharsets;
import java.util.Collections;
import java.util.HashSet;
import java.util.Set;

/**
 * Privileged Android system service bridging:
 * - Notifications -> host `favor-notifyd` (`59.5`)
 * - 2-way Clipboard (Android <-> host Wayland `wl-copy`/`wl-paste`, `59.5`)
 * - Host geolocation -> Android LocationManager test provider (`59.6`)
 * - Package install/uninstall & boot notifications (`59.7`)
 */
public class FavorBridgeService extends NotificationListenerService {
    private static final String TAG = "FavorBridge";
    public static final String BRIDGE_SOCKET = "/run/favor-host/bridge.sock";

    private ClipboardManager clipboard;
    private LocationManager locationManager;
    private static volatile FavorBridgeService instance;
    /** Programs waiting for a location right now. */
    private volatile Set<String> locationPrograms = Collections.emptySet();
    private Handler mainHandler;
    private volatile String lastSyncedClip = "";
    private volatile boolean running = true;
    private final BootAndPackageReceiver programReceiver = new BootAndPackageReceiver();

    public static JSONObject sendRpc(JSONObject payload) {
        try (LocalSocket sock = new LocalSocket()) {
            sock.connect(new LocalSocketAddress(BRIDGE_SOCKET, LocalSocketAddress.Namespace.FILESYSTEM));
            OutputStreamWriter out = new OutputStreamWriter(sock.getOutputStream(), StandardCharsets.UTF_8);
            out.write(payload.toString());
            out.write('\n');
            out.flush();
            BufferedReader in = new BufferedReader(new InputStreamReader(sock.getInputStream(), StandardCharsets.UTF_8));
            String line = in.readLine();
            if (line != null && !line.isEmpty()) {
                return new JSONObject(line);
            }
        } catch (Exception e) {
            Log.w(TAG, "Bridge RPC failed: " + e.getMessage());
        }
        return null;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        mainHandler = new Handler(Looper.getMainLooper());
        clipboard = (ClipboardManager) getSystemService(CLIPBOARD_SERVICE);
        locationManager = (LocationManager) getSystemService(LOCATION_SERVICE);
        TypingService.prepare(this);

        // Android reports installs only to receivers registered by a running program.
        IntentFilter programs = new IntentFilter();
        programs.addAction(Intent.ACTION_PACKAGE_ADDED);
        programs.addAction(Intent.ACTION_PACKAGE_REMOVED);
        programs.addDataScheme("package");
        registerReceiver(programReceiver, programs, Context.RECEIVER_EXPORTED);
        // The settings of the desktop show what was answered here.
        getPackageManager().addOnPermissionsChangeListener(uid -> {
            String[] names = getPackageManager().getPackagesForUid(uid);
            if (uid < Process.FIRST_APPLICATION_UID || names == null) return;
            new Thread(() -> {
                for (String name : names) Programs.send(this, name);
            }).start();
        });

        if (clipboard != null) {
            clipboard.addPrimaryClipChangedListener(() -> {
                ClipData clip = clipboard.getPrimaryClip();
                if (clip == null || clip.getItemCount() == 0) return;
                CharSequence cs = clip.getItemAt(0).coerceToText(this);
                if (cs == null) return;
                String text = cs.toString();
                if (text.equals(lastSyncedClip)) return;
                lastSyncedClip = text;
                new Thread(() -> {
                    try {
                        JSONObject msg = new JSONObject();
                        msg.put("type", "clipboard_set");
                        msg.put("text", text);
                        sendRpc(msg);
                    } catch (Exception ignored) {
                    }
                }).start();
            });
        }

        // Background thread syncing Host -> Android clipboard (`59.5`) and host geolocation (`59.6`).
        new Thread(this::hostSyncLoop, "FavorHostSync").start();
    }

    @Override
    public void onDestroy() {
        running = false;
        unregisterReceiver(programReceiver);
        super.onDestroy();
    }

    private void hostSyncLoop() {
        boolean locProviderReady = initLocationProvider();
        int tick = 0;
        while (running) {
            try {
                // Poll host Wayland clipboard (`clipboard_get`) every 1s.
                JSONObject req = new JSONObject();
                req.put("type", "clipboard_get");
                JSONObject resp = sendRpc(req);
                if (resp != null && resp.optBoolean("ok", false)) {
                    JSONObject data = resp.optJSONObject("data");
                    if (data != null) {
                        String hostText = data.optString("text", "");
                        if (!hostText.isEmpty() && !hostText.equals(lastSyncedClip) && clipboard != null) {
                            lastSyncedClip = hostText;
                            String toApply = hostText;
                            mainHandler.post(() -> {
                                try {
                                    clipboard.setPrimaryClip(ClipData.newPlainText("FavorOS", toApply));
                                } catch (Exception ignored) {
                                }
                            });
                        }
                    }
                }

                // Every 5s, and only while some program wants to know the location.
                if (locProviderReady && tick % 5 == 0 && !locationPrograms.isEmpty()) {
                    syncHostLocation();
                }
                tick++;
                Thread.sleep(1000);
            } catch (InterruptedException ie) {
                break;
            } catch (Exception ignored) {
                try {
                    Thread.sleep(2000);
                } catch (InterruptedException ie) {
                    break;
                }
            }
        }
    }

    private boolean initLocationProvider() {
        if (locationManager == null) return false;
        try {
            ProviderProperties props = new ProviderProperties.Builder()
                    .setHasNetworkRequirement(false)
                    .setHasSatelliteRequirement(false)
                    .setHasCellRequirement(false)
                    .setHasMonetaryCost(false)
                    .setHasAltitudeSupport(false)
                    .setHasSpeedSupport(false)
                    .setHasBearingSupport(false)
                    .setPowerUsage(ProviderProperties.POWER_USAGE_LOW)
                    .setAccuracy(ProviderProperties.ACCURACY_FINE)
                    .build();
            locationManager.addTestProvider(LocationManager.GPS_PROVIDER, props);
            locationManager.setTestProviderEnabled(LocationManager.GPS_PROVIDER, true);
            locationManager.addProviderRequestChangedListener(Runnable::run, this::onLocationWanted);
            return true;
        } catch (Exception e) {
            Log.w(TAG, "Test location provider unavailable: " + e.getMessage());
            return false;
        }
    }

    private void onLocationWanted(String provider, ProviderRequest request) {
        if (!LocationManager.GPS_PROVIDER.equals(provider)) return;
        Set<String> programs = new HashSet<>();
        if (request.isActive()) {
            WorkSource source = request.getWorkSource();
            for (int i = 0; i < source.size(); i++) {
                String name = source.getPackageName(i);
                if (name != null) programs.add(name);
            }
        }
        locationPrograms = programs;
    }

    /** One location serves every program, so all that wait for it must be allowed to have it. */
    private void syncHostLocation() {
        try {
            JSONObject data = null;
            for (String program : locationPrograms) {
                JSONObject req = new JSONObject();
                req.put("type", "location_get");
                req.put("package", program);
                JSONObject resp = sendRpc(req);
                if (resp == null || !resp.optBoolean("ok", false)) return;
                data = resp.optJSONObject("data");
                if (data == null || !data.optBoolean("allowed", false)) return;
            }
            if (data == null) return;
            double lat = data.optDouble("latitude", 0.0);
            double lon = data.optDouble("longitude", 0.0);
            float acc = (float) data.optDouble("accuracy_m", 100.0);
            Location loc = new Location(LocationManager.GPS_PROVIDER);
            loc.setLatitude(lat);
            loc.setLongitude(lon);
            loc.setAccuracy(acc);
            loc.setTime(System.currentTimeMillis());
            loc.setElapsedRealtimeNanos(SystemClock.elapsedRealtimeNanos());
            locationManager.setTestProviderLocation(LocationManager.GPS_PROVIDER, loc);
        } catch (Exception ignored) {
        }
    }

    @Override
    public void onNotificationPosted(StatusBarNotification sbn) {
        if (sbn == null) return;
        Notification n = sbn.getNotification();
        if (n == null || (n.flags & Notification.FLAG_ONGOING_EVENT) != 0) return;
        Bundle extras = n.extras;
        if (extras == null) return;

        String pkg = sbn.getPackageName();
        String title = charSeq(extras.getCharSequence(Notification.EXTRA_TITLE));
        String body = charSeq(extras.getCharSequence(Notification.EXTRA_TEXT));
        if (title.isEmpty() && body.isEmpty()) return;

        String appName = resolveAppLabel(pkg);
        String key = sbn.getKey();
        int urgency = n.priority >= Notification.PRIORITY_HIGH ? 2 : 1;

        new Thread(() -> {
            try {
                JSONObject msg = new JSONObject();
                msg.put("type", "notify_show");
                msg.put("key", key);
                msg.put("package", pkg);
                msg.put("app_name", appName);
                msg.put("title", title);
                msg.put("body", body);
                msg.put("urgency", urgency);
                sendRpc(msg);
            } catch (Exception ignored) {
            }
        }).start();
    }

    @Override
    public void onNotificationRemoved(StatusBarNotification sbn) {
        if (sbn == null) return;
        String key = sbn.getKey();
        new Thread(() -> {
            try {
                JSONObject msg = new JSONObject();
                msg.put("type", "notify_close");
                msg.put("key", key);
                sendRpc(msg);
            } catch (Exception ignored) {
            }
        }).start();
    }

    /** A click on the desktop: the program opens where the notification leads. */
    static void openNotification(String key) throws Exception {
        FavorBridgeService service = instance;
        if (service == null) return;
        StatusBarNotification[] found = service.getActiveNotifications(new String[] {key});
        if (found == null || found.length == 0) return;
        Notification n = found[0].getNotification();
        if (n.contentIntent != null) {
            ActivityOptions options = ActivityOptions.makeBasic();
            options.setPendingIntentBackgroundActivityStartMode(
                    ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED);
            n.contentIntent.send(options.toBundle());
            Windows.get(service).raise(found[0].getPackageName());
        }
        if (n.contentIntent == null || (n.flags & Notification.FLAG_AUTO_CANCEL) != 0) {
            service.cancelNotification(key);
        }
    }

    static void dismissNotification(String key) {
        FavorBridgeService service = instance;
        if (service != null) service.cancelNotification(key);
    }

    @Override
    public void onListenerConnected() {
        instance = this;
    }

    @Override
    public void onListenerDisconnected() {
        instance = null;
    }

    private String resolveAppLabel(String pkg) {
        try {
            PackageManager pm = getPackageManager();
            ApplicationInfo info = pm.getApplicationInfo(pkg, 0);
            CharSequence label = pm.getApplicationLabel(info);
            if (label != null && label.length() > 0) return label.toString();
        } catch (Exception ignored) {
        }
        return pkg;
    }

    private static String charSeq(CharSequence cs) {
        return cs == null ? "" : cs.toString();
    }
}
