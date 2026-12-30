package ua.pp.favoros.bridge;

import android.app.ActivityManager.RunningTaskInfo;
import android.app.ActivityOptions;
import android.app.ActivityTaskManager;
import android.app.TaskStackListener;
import android.app.WindowConfiguration;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.graphics.Rect;
import android.graphics.Region;
import android.graphics.RegionIterator;
import android.hardware.display.DisplayManager;
import android.hardware.display.DisplayManagerGlobal;
import android.hardware.input.InputManager;
import android.hardware.input.InputManagerGlobal;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.net.Uri;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.PowerManager;
import android.os.RemoteException;
import android.os.SystemClock;
import android.provider.Settings;
import android.os.UserHandle;
import android.util.Log;
import android.view.Display;
import android.view.DisplayInfo;
import android.view.ISystemGestureExclusionListener;
import android.view.IWindowManager;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.WindowManager;
import android.view.WindowManagerGlobal;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.TreeMap;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * One program, one window.
 *
 * Every task gets a display of its own; `favor_hwcomposer_wayland` shows each display as a window
 * of the FavorOS desktop (the protocol between the two is described in `windows.h`). This class
 * opens and closes the displays, puts tasks on them and passes the desktop's mouse, touch and
 * focus to the right display. Keys come from an input device and go wherever the focus is.
 */
final class Windows {
    private static final String TAG = "FavorWindows";
    private static final String SOCKET = "favor_windows";
    private static final int MAX_PORT = 250;
    private static final int FIXED_TO_USER_ROTATION = 2;
    private static final int KEYS = 16;
    private static final int TAP_DP = 14;
    private static final long TAP_MS = 600;
    private static final long DISPLAY_TIMEOUT_MS = 10_000;
    private static final long TURN_REST_MS = 150;

    private static Windows sInstance;

    static synchronized Windows get(Context context) {
        if (sInstance == null) sInstance = new Windows(context.getApplicationContext());
        return sInstance;
    }

    private static final class Win {
        int port;
        volatile int display = Display.INVALID_DISPLAY;
        int dpi = 160;
        int task = -1;  // the task the window belongs to
        String program = "";
        String title = "";
        int width, height;
        Integer orientation;  // the last one it was turned to
        ComponentName page;    // in front
        Integer asked;         // while running, by the page in front
        boolean askedAnew;     // since the last look
        boolean remembered;   // the user has given it this size before
        int shape;  // 0 any, 1 wide only, 2 tall only
        int turn;   // how the page wants the screen, the same way
        KeyHints hints;
        final List<Runnable> whenReady = new ArrayList<>();
        // Mouse and fingers, touched by the reader thread only.
        int buttons;
        long downTime;
        final TreeMap<Integer, float[]> fingers = new TreeMap<>();
        long touchTime;
        float[] tap;  // where the only finger went down, while it has not left that place
    }

    private final Context context;
    private final Handler handler;
    private final DisplayManager displays;
    private final ActivityTaskManager tasks;
    private final InputManager input;
    private final IWindowManager wm;
    private final PowerManager.WakeLock awake;
    private final Map<Integer, Win> wins = new ConcurrentHashMap<>();
    private volatile OutputStream out;
    private boolean started;
    private int focused;
    private int layout;
    private int onScreen = -1;

    private Windows(Context context) {
        this.context = context;
        HandlerThread thread = new HandlerThread(TAG);
        thread.start();
        handler = new Handler(thread.getLooper());
        displays = context.getSystemService(DisplayManager.class);
        tasks = ActivityTaskManager.getInstance();
        input = context.getSystemService(InputManager.class);
        wm = WindowManagerGlobal.getWindowManagerService();
        // The desktop decides when the screen goes dark; Android must not sleep behind a window.
        awake = context.getSystemService(PowerManager.class).newWakeLock(
                PowerManager.SCREEN_BRIGHT_WAKE_LOCK | PowerManager.ACQUIRE_CAUSES_WAKEUP, TAG);
        awake.setReferenceCounted(false);
    }

    synchronized void start() {
        if (started) return;
        started = true;
        displays.registerDisplayListener(new DisplayManager.DisplayListener() {
            @Override
            public void onDisplayAdded(int id) {
                displayAdded(id);
            }

            @Override
            public void onDisplayRemoved(int id) {
            }

            @Override
            public void onDisplayChanged(int id) {
                displayAdded(id);
            }
        }, handler);
        tasks.registerTaskStackListener(new TaskStackListener() {
            @Override
            public void onTaskMovedToFront(RunningTaskInfo info) {
                handler.post(() -> taskInFront(info));
            }

            @Override
            public void onTaskDisplayChanged(int taskId, int display) {
                handler.post(() -> {
                    RunningTaskInfo info = taskInfo(taskId);
                    if (info != null) taskInFront(info);
                });
            }

            @Override
            public void onTaskRemoved(int taskId) {
                handler.post(() -> taskGone(taskId));
            }

            @Override
            public void onTaskMovedToBack(RunningTaskInfo info) {
                // «Back» on the first page of a program: its window closes, its services stay.
                handler.post(() -> {
                    Win w = byTask(info.taskId);
                    if (w != null) close(w);
                });
            }

            @Override
            public void onTaskDescriptionChanged(RunningTaskInfo info) {
                handler.post(() -> {
                    Win w = byTask(info.taskId);
                    if (w != null) setTitle(w, titleOf(info));
                });
            }

            @Override
            public void onActivityRequestedOrientationChanged(int taskId, int orientation) {
                handler.post(() -> {
                    Win w = byTask(taskId);
                    if (w == null) return;
                    w.asked = orientation;
                    w.askedAnew = true;
                });
                orientationsChanged();
            }

            @Override
            public void onTaskStackChanged() {
                orientationsChanged();
            }
        });
        new Thread(this::readLoop, TAG + "Reader").start();
    }

    // ---- opening ----------------------------------------------------------------------------

    void open(String program, String uri, String token) throws Exception {
        PackageManager pm = context.getPackageManager();
        Intent intent;
        if (uri != null && !uri.isEmpty()) {
            intent = uri.startsWith("intent:") ? safeIntent(uri)
                    : new Intent(Intent.ACTION_VIEW, Uri.parse(uri));
            if (program != null && !program.isEmpty()) intent.setPackage(program);
            intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        } else {
            intent = pm.getLaunchIntentForPackage(program);
            if (intent == null) intent = pm.getLeanbackLaunchIntentForPackage(program);
            if (intent == null) throw new IllegalArgumentException(program + " has nothing to open");
        }
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        ResolveInfo found = pm.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY);
        if (found == null) found = pm.resolveActivity(intent, 0);
        if (found == null) throw new IllegalArgumentException("no program opens " + intent.getData());
        ActivityInfo activity = found.activityInfo;
        boolean plain = uri == null || uri.isEmpty();

        final Intent start = intent;
        CountDownLatch done = new CountDownLatch(1);
        String[] error = new String[1];
        handler.post(() -> {
            Win known = byProgram(activity.packageName);
            if (known != null) {
                send("raise", known.port, token == null ? "" : token);
                RunningTaskInfo info = taskInfo(known.task);
                if (plain && info != null && info.numActivities > 0) {
                    focus(known);
                    done.countDown();
                    return;
                }
                error[0] = launch(start, known);
                done.countDown();
                return;
            }
            Win w = newWindow(activity.packageName, labelOf(activity.packageName),
                    wantsPortrait(activity.screenOrientation));
            if (w == null) {
                error[0] = "no window";
                done.countDown();
                return;
            }
            w.whenReady.add(() -> {
                error[0] = launch(start, w);
                if (error[0] != null) close(w);
                done.countDown();
            });
            // Nothing came to live there, for example the program answered in another window.
            handler.postDelayed(() -> {
                if (wins.get(w.port) == w && w.task < 0) close(w);
            }, DISPLAY_TIMEOUT_MS);
        });
        if (!done.await(DISPLAY_TIMEOUT_MS + 2000, TimeUnit.MILLISECONDS)) {
            throw new IllegalStateException("the window did not open");
        }
        if (error[0] != null) throw new IllegalStateException(error[0]);
    }

    /** The window of a program whose notification was clicked. */
    void raise(String program) {
        handler.post(() -> {
            Win known = byProgram(program);
            if (known == null) return;
            send("raise", known.port, "");
            focus(known);
        });
    }

    /** A link may name a program, never one of its closed doors. */
    private static Intent safeIntent(String uri) throws Exception {
        Intent i = Intent.parseUri(uri, Intent.URI_INTENT_SCHEME);
        i.addCategory(Intent.CATEGORY_BROWSABLE);
        i.setComponent(null);
        i.setSelector(null);
        return i;
    }

    private String launch(Intent intent, Win w) {
        try {
            ActivityOptions options = ActivityOptions.makeBasic();
            options.setLaunchDisplayId(w.display);
            options.setLaunchWindowingMode(WindowConfiguration.WINDOWING_MODE_FULLSCREEN);
            context.startActivityAsUser(intent, options.toBundle(), UserHandle.CURRENT);
            return null;
        } catch (Exception e) {
            Log.w(TAG, "launch", e);
            return String.valueOf(e.getMessage());
        }
    }

    private Win newWindow(String program, String title, boolean portrait) {
        if (out == null) return null;
        int port = 1;
        while (wins.containsKey(port)) port++;
        if (port > MAX_PORT) return null;
        Win w = new Win();
        w.port = port;
        w.program = program;
        w.title = title == null ? "Android" : title;
        w.width = portrait ? 460 : 1040;
        w.height = portrait ? 820 : 720;
        try {
            JSONObject msg = new JSONObject().put("type", "window_open").put("task_id", port)
                    .put("package", program).put("title", w.title);
            JSONObject r = FavorBridgeService.sendRpc(msg);
            JSONObject data = r == null ? null : r.optJSONObject("data");
            JSONObject size = data == null ? null : data.optJSONObject("window");
            if (size != null && size.optInt("width") > 0 && size.optInt("height") > 0) {
                w.width = size.optInt("width");
                w.height = size.optInt("height");
                w.remembered = true;
            }
        } catch (Exception e) {
            Log.w(TAG, "size of " + program, e);
        }
        wins.put(port, w);
        awake.acquire();
        send("open", port, w.width, w.height, program, w.title);
        return w;
    }

    private void displayAdded(int id) {
        Display d = displays.getDisplay(id);
        if (d == null) return;
        DisplayInfo info = new DisplayInfo();
        d.getDisplayInfo(info);
        if (info.address == null) return;
        int port = info.address.getPort() & 0xff;
        Win w = wins.get(port);
        if (port == 0 || w == null || w.display == id) return;
        try {
            wm.setWindowingMode(id, WindowConfiguration.WINDOWING_MODE_FULLSCREEN);
            wm.setFixedToUserRotation(id, FIXED_TO_USER_ROTATION);
            wm.setIgnoreOrientationRequest(id, true);
            wm.setDisplayImePolicy(id, WindowManager.DISPLAY_IME_POLICY_LOCAL);
            wm.setForcedDisplayDensityForUser(id, w.dpi, UserHandle.USER_CURRENT);
        } catch (Exception e) {
            Log.w(TAG, "display " + id, e);
        }
        w.display = id;
        try {
            wm.registerSystemGestureExclusionListener(edges, id);
        } catch (Exception e) {
            Log.w(TAG, "edges of " + id, e);
        }
        List<Runnable> ready = new ArrayList<>(w.whenReady);
        w.whenReady.clear();
        for (Runnable r : ready) r.run();
    }

    /** Where a program drags something of its own from the edge: no «back» of the desktop there. */
    private final ISystemGestureExclusionListener edges =
            new ISystemGestureExclusionListener.Stub() {
        @Override
        public void onSystemGestureExclusionChanged(int display, Region part, Region whole) {
            handler.post(() -> {
                Win w = byDisplay(display);
                if (w == null) return;
                List<Object> f = new ArrayList<>(List.of("edges", w.port));
                RegionIterator it = new RegionIterator(part);
                Rect r = new Rect();
                while (it.next(r) && f.size() < 2 + 4 * 32) {
                    f.addAll(List.of(r.left, r.top, r.width(), r.height()));
                }
                send(f.toArray());
            });
        }
    };

    // ---- tasks ------------------------------------------------------------------------------

    private RunningTaskInfo taskInfo(int taskId) {
        for (RunningTaskInfo t : tasks.getTasks(200)) {
            if (t.taskId == taskId) return t;
        }
        return null;
    }

    private Win byTask(int taskId) {
        for (Win w : wins.values()) {
            if (w.task == taskId) return w;
        }
        return null;
    }

    private Win byDisplay(int display) {
        for (Win w : wins.values()) {
            if (w.display == display) return w;
        }
        return null;
    }

    private Win byProgram(String program) {
        for (Win w : wins.values()) {
            if (w.program.equals(program)) return w;
        }
        return null;
    }

    /** Questions of the system («open with», «allow?») stay over the program that asked. */
    private static boolean isQuestion(RunningTaskInfo info) {
        ComponentName c = info.topActivity != null ? info.topActivity : info.baseActivity;
        if (c == null) return false;
        String p = c.getPackageName();
        return p.equals("android") || p.endsWith(".intentresolver")
                || p.endsWith(".permissioncontroller") || p.endsWith(".packageinstaller")
                || p.equals("ua.pp.favoros.bridge");
    }

    private void taskInFront(RunningTaskInfo info) {
        if (info.getActivityType() != WindowConfiguration.ACTIVITY_TYPE_STANDARD
                && info.getActivityType() != WindowConfiguration.ACTIVITY_TYPE_UNDEFINED) {
            return;
        }
        Win there = byDisplay(info.displayId);
        if (there != null) {
            if (there.task == info.taskId) {
                setTitle(there, titleOf(info));
                return;
            }
            if (there.task < 0) {
                there.task = info.taskId;
                String program = programOf(info);
                if (program != null) there.program = program;
                setTitle(there, titleOf(info));
                return;
            }
            if (isQuestion(info)) return;
        }
        Win own = byTask(info.taskId);
        if (own != null) {
            // It was started over from another window: back to its own.
            if (own.display != Display.INVALID_DISPLAY) move(info.taskId, own);
            send("raise", own.port, "");
            return;
        }
        String program = programOf(info);
        // The bridge asks in windows of the desktop and shows nothing here.
        if (program == null || program.equals("ua.pp.favoros.bridge")) return;
        Win w = newWindow(program, titleOf(info), info.topActivityInfo != null
                && wantsPortrait(info.topActivityInfo.screenOrientation));
        if (w == null) return;
        w.task = info.taskId;
        w.whenReady.add(() -> move(info.taskId, w));
    }

    private void move(int taskId, Win w) {
        try {
            ActivityTaskManager.getService().moveRootTaskToDisplay(taskId, w.display);
        } catch (Exception e) {
            Log.w(TAG, "move " + taskId, e);
        }
    }

    private void taskGone(int taskId) {
        Win w = byTask(taskId);
        if (w == null) return;
        w.task = -1;
        // A program that starts itself anew needs a moment.
        handler.postDelayed(() -> {
            if (wins.get(w.port) != w || w.task >= 0) return;
            for (RunningTaskInfo t : tasksOn(w)) {
                w.task = t.taskId;
                setTitle(w, titleOf(t));
                return;
            }
            close(w);
        }, 400);
    }

    private List<RunningTaskInfo> tasksOn(Win w) {
        List<RunningTaskInfo> found = new ArrayList<>();
        if (w.display == Display.INVALID_DISPLAY) return found;
        for (RunningTaskInfo t : tasks.getTasks(200)) {
            if (t.displayId == w.display && t.numActivities > 0) found.add(t);
        }
        return found;
    }

    void closeProgram(String program) {
        handler.post(() -> {
            for (Win w : wins.values()) {
                if (w.program.equals(program)) close(w);
            }
        });
    }

    private void close(Win w) {
        if (!wins.remove(w.port, w)) return;
        if (w.hints != null) w.hints.hide();
        // Tasks of a display that goes away would move to display 0, unseen.
        for (RunningTaskInfo t : tasksOn(w)) tasks.removeTask(t.taskId);
        if (w.task >= 0) tasks.removeTask(w.task);
        send("close", w.port);
        if (wins.isEmpty()) awake.release();
        rpc("window_close", w);
    }

    private void rpc(String type, Win w) {
        JSONObject msg = new JSONObject();
        try {
            msg.put("type", type).put("task_id", w.port).put("package", w.program);
            if (type.equals("window_geometry")) {
                msg.put("x", 0).put("y", 0).put("width", w.width).put("height", w.height);
            }
        } catch (Exception ignored) {
        }
        new Thread(() -> FavorBridgeService.sendRpc(msg)).start();
    }

    String list() {
        JSONArray a = new JSONArray();
        for (Win w : wins.values()) {
            try {
                a.put(new JSONObject().put("window", w.port).put("display", w.display)
                        .put("task", w.task).put("package", w.program).put("title", w.title));
            } catch (Exception ignored) {
            }
        }
        return a.toString();
    }

    // ---- how a window looks -------------------------------------------------------------------

    private static boolean wantsPortrait(int o) {
        return o == ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                || o == ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                || o == ActivityInfo.SCREEN_ORIENTATION_USER_PORTRAIT
                || o == ActivityInfo.SCREEN_ORIENTATION_REVERSE_PORTRAIT;
    }

    private static boolean wantsLandscape(int o) {
        return o == ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                || o == ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                || o == ActivityInfo.SCREEN_ORIENTATION_USER_LANDSCAPE
                || o == ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE;
    }

    /** Programs change their mind while they open one page after another: only the last one counts. */
    private void orientationsChanged() {
        handler.removeCallbacks(turnWindows);
        handler.postDelayed(turnWindows, TURN_REST_MS);
    }

    private final Runnable turnWindows = this::turnAll;

    private void turnAll() {
        for (RunningTaskInfo info : tasks.getTasks(200)) {
            Win w = byTask(info.taskId);
            if (w != null) turn(w, orientationOf(w, info));
        }
    }

    /** What the page in front wants: what it asked for while running, otherwise what its manifest says. */
    private static int orientationOf(Win w, RunningTaskInfo info) {
        if (!Objects.equals(w.page, info.topActivity)) {
            // A page may ask before it is known to be in front.
            if (!w.askedAnew) w.asked = null;
            w.page = info.topActivity;
        }
        w.askedAnew = false;
        if (w.asked != null) return w.asked;
        return info.topActivityInfo == null
                ? ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED : info.topActivityInfo.screenOrientation;
    }

    /**
     * A phone would be turned; here the window changes its shape. Where it cannot, or the user
     * makes it narrow again, a wide program keeps its proportions between black bars.
     */
    private void turn(Win w, int orientation) {
        // Pages that are not games fill a wide window well.
        int shape = wantsLandscape(orientation) ? 1
                : wantsPortrait(orientation) && Programs.isGame(context, w.program) ? 2 : 0;
        if (shape != w.shape) {
            Log.i(TAG, w.program + ": shape " + shape);
            w.shape = shape;
            send("shape", w.port, shape);
        }
        int turn = wantsLandscape(orientation) ? 1 : wantsPortrait(orientation) ? 2 : 0;
        if (turn != w.turn) {
            w.turn = turn;
            send("turn", w.port, turn);
        }
        Integer before = w.orientation;
        w.orientation = orientation;
        if (before == null ? w.remembered : before == orientation) return;
        boolean wide = w.width >= w.height;
        if ((wantsLandscape(orientation) && !wide) || (wantsPortrait(orientation) && wide)) {
            send("size", w.port, w.height, w.width);
        }
    }

    private static String programOf(RunningTaskInfo info) {
        if (info.baseActivity != null) return info.baseActivity.getPackageName();
        ComponentName c = info.baseIntent == null ? null : info.baseIntent.getComponent();
        return c == null ? null : c.getPackageName();
    }

    private String titleOf(RunningTaskInfo info) {
        if (info.taskDescription != null) {
            String label = info.taskDescription.getLabel();
            if (label != null && !label.isEmpty()) return label;
        }
        String program = programOf(info);
        return program == null ? null : labelOf(program);
    }

    private String labelOf(String program) {
        PackageManager pm = context.getPackageManager();
        try {
            return pm.getApplicationLabel(pm.getApplicationInfo(program, 0)).toString();
        } catch (PackageManager.NameNotFoundException e) {
            return program;
        }
    }

    private void setTitle(Win w, String title) {
        if (title == null || title.equals(w.title)) return;
        w.title = title;
        send("title", w.port, title);
    }

    private void focus(Win w) {
        if (w.display == Display.INVALID_DISPLAY) return;
        try {
            ActivityTaskManager.getService().focusTopTask(w.display);
        } catch (Exception e) {
            Log.w(TAG, "focus", e);
        }
    }

    // ---- the desktop --------------------------------------------------------------------------

    private void send(Object... fields) {
        OutputStream o = out;
        if (o == null) return;
        StringBuilder s = new StringBuilder();
        for (Object f : fields) {
            if (s.length() > 0) s.append('\t');
            s.append(String.valueOf(f).replaceAll("[\\t\\r\\n]", " "));
        }
        s.append('\n');
        synchronized (this) {
            try {
                o.write(s.toString().getBytes(StandardCharsets.UTF_8));
                o.flush();
            } catch (IOException e) {
                Log.w(TAG, "send", e);
            }
        }
    }

    private void readLoop() {
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY);
        while (true) {
            try (LocalSocket sock = new LocalSocket()) {
                sock.connect(new LocalSocketAddress(SOCKET, LocalSocketAddress.Namespace.RESERVED));
                out = sock.getOutputStream();
                BufferedReader in = new BufferedReader(
                        new InputStreamReader(sock.getInputStream(), StandardCharsets.UTF_8));
                String line;
                while ((line = in.readLine()) != null) {
                    try {
                        received(line.split("\t", -1));
                    } catch (RuntimeException e) {
                        Log.w(TAG, line, e);
                    }
                }
            } catch (IOException e) {
                Log.w(TAG, "desktop: " + e.getMessage());
            }
            out = null;
            handler.post(() -> {
                for (Win w : wins.values()) close(w);
            });
            SystemClock.sleep(1000);
        }
    }

    private void received(String[] f) {
        int port = Integer.parseInt(f[1]);
        if (f[0].equals("text")) {
            handler.post(() -> TypingService.type(f[2]));
            return;
        }
        if (f[0].equals("layout")) {
            handler.post(() -> setLayout(port));
            return;
        }
        Win w = wins.get(port);
        if (w == null) return;
        switch (f[0]) {
            case "p":
                // A click, not a move: the pointer lying under the window moves along with it.
                if (f[2].equals("1")) keyboardOnScreen(false);
                mouse(w, Integer.parseInt(f[2]), Float.parseFloat(f[3]), Float.parseFloat(f[4]),
                        Integer.parseInt(f[5]));
                break;
            case "s":
                scroll(w, Float.parseFloat(f[2]), Float.parseFloat(f[3]), Float.parseFloat(f[4]),
                        Float.parseFloat(f[5]));
                break;
            case "t":
                touch(w, Integer.parseInt(f[2]), Integer.parseInt(f[3]), Float.parseFloat(f[4]),
                        Float.parseFloat(f[5]));
                break;
            case "back":
                back(w);
                break;
            case "scale":
                handler.post(() -> scaled(w, Integer.parseInt(f[2]), Integer.parseInt(f[3]),
                        Integer.parseInt(f[4])));
                break;
            case "closed":
                handler.post(() -> close(w));
                break;
            case "hints":
                handler.post(() -> hints(w, f));
                break;
            case "focus":
                handler.post(() -> {
                    if (f[2].equals("1")) {
                        focused = port;
                        focus(w);
                    }
                });
                break;
            case "shown":
                handler.post(() -> {
                    if (w.display == Display.INVALID_DISPLAY) return;
                    // A hidden window draws nothing and its program rests.
                    DisplayManagerGlobal.getInstance().requestDisplayPower(w.display,
                            f[2].equals("1") ? Display.STATE_ON : Display.STATE_OFF);
                });
                break;
            default:
                break;
        }
    }

    private void hints(Win w, String[] f) {
        if (w.display == Display.INVALID_DISPLAY) {
            w.whenReady.add(() -> hints(w, f));
            return;
        }
        try {
            if (w.hints != null) w.hints.hide();
            w.hints = f.length > 2 ? KeyHints.show(context, w.display, f, 2) : null;
        } catch (RuntimeException e) {
            w.hints = null;
            Log.w(TAG, "hints", e);
        }
    }

    private void scaled(Win w, int dpi, int width, int height) {
        boolean resized = width != w.width || height != w.height;
        w.width = width;
        w.height = height;
        if (resized) rpc("window_geometry", w);
        if (dpi == w.dpi) return;
        w.dpi = dpi;
        if (w.display == Display.INVALID_DISPLAY) return;
        try {
            wm.setForcedDisplayDensityForUser(w.display, dpi, UserHandle.USER_CURRENT);
        } catch (RemoteException e) {
            Log.w(TAG, "density", e);
        }
    }

    // ---- input ----------------------------------------------------------------------------------

    private void inject(Win w, InputEvent e) {
        if (w.display == Display.INVALID_DISPLAY) return;
        e.setDisplayId(w.display);
        InputManagerGlobal.getInstance()
                .injectInputEvent(e, InputManager.INJECT_INPUT_EVENT_MODE_ASYNC);
    }

    private static MotionEvent.PointerProperties pointer(int id, int tool) {
        MotionEvent.PointerProperties p = new MotionEvent.PointerProperties();
        p.id = id;
        p.toolType = tool;
        return p;
    }

    private static MotionEvent.PointerCoords at(float x, float y, float pressure) {
        MotionEvent.PointerCoords c = new MotionEvent.PointerCoords();
        c.x = x;
        c.y = y;
        c.pressure = pressure;
        c.size = 1;
        return c;
    }

    private MotionEvent mouseEvent(Win w, int action, MotionEvent.PointerCoords c, int button) {
        long now = SystemClock.uptimeMillis();
        MotionEvent e = MotionEvent.obtain(w.buttons != 0 || w.downTime != 0 ? w.downTime : now, now,
                action, 1,
                new MotionEvent.PointerProperties[] {pointer(0, MotionEvent.TOOL_TYPE_MOUSE)},
                new MotionEvent.PointerCoords[] {c}, 0, w.buttons, 1, 1, 0, 0,
                InputDevice.SOURCE_MOUSE, 0);
        if (button != 0) e.setActionButton(button);
        return e;
    }

    private static int button(int code) {
        switch (code) {
            case 0x111:
                return MotionEvent.BUTTON_SECONDARY;
            case 0x112:
                return MotionEvent.BUTTON_TERTIARY;
            case 0x115:
                return MotionEvent.BUTTON_FORWARD;
            default:
                return MotionEvent.BUTTON_PRIMARY;
        }
    }

    private void mouse(Win w, int action, float x, float y, int code) {
        float pressure = w.buttons != 0 ? 1 : 0;
        switch (action) {
            case 0:
                inject(w, mouseEvent(w, w.buttons != 0 ? MotionEvent.ACTION_MOVE
                        : MotionEvent.ACTION_HOVER_MOVE, at(x, y, pressure), 0));
                break;
            case 1: {
                int b = button(code);
                boolean first = w.buttons == 0;
                if (first) {
                    inject(w, mouseEvent(w, MotionEvent.ACTION_HOVER_EXIT, at(x, y, 0), 0));
                    w.downTime = SystemClock.uptimeMillis();
                }
                w.buttons |= b;
                if (first) inject(w, mouseEvent(w, MotionEvent.ACTION_DOWN, at(x, y, 1), 0));
                inject(w, mouseEvent(w, MotionEvent.ACTION_BUTTON_PRESS, at(x, y, 1), b));
                break;
            }
            case 2: {
                int b = button(code);
                if ((w.buttons & b) == 0) return;
                w.buttons &= ~b;
                inject(w, mouseEvent(w, MotionEvent.ACTION_BUTTON_RELEASE, at(x, y, 1), b));
                if (w.buttons != 0) return;
                inject(w, mouseEvent(w, MotionEvent.ACTION_UP, at(x, y, 0), 0));
                w.downTime = 0;
                inject(w, mouseEvent(w, MotionEvent.ACTION_HOVER_ENTER, at(x, y, 0), 0));
                break;
            }
            default:
                if (w.buttons != 0) {
                    inject(w, mouseEvent(w, MotionEvent.ACTION_CANCEL, at(x, y, 0), 0));
                    w.buttons = 0;
                    w.downTime = 0;
                } else {
                    inject(w, mouseEvent(w, MotionEvent.ACTION_HOVER_EXIT, at(x, y, 0), 0));
                }
        }
    }

    private void scroll(Win w, float x, float y, float h, float v) {
        MotionEvent.PointerCoords c = at(x, y, 0);
        c.setAxisValue(MotionEvent.AXIS_HSCROLL, h);
        c.setAxisValue(MotionEvent.AXIS_VSCROLL, v);
        inject(w, mouseEvent(w, MotionEvent.ACTION_SCROLL, c, 0));
    }

    /** The field that is typed into: its kind, whether it was just tapped, its text cursor. */
    void field(int kind, boolean asked, float x, float y, float height) {
        send("field", kind, asked ? 1 : 0, Math.round(x), Math.round(y), Math.round(height));
    }

    void capitals(boolean on) {
        send("capitals", on ? 1 : 0);
    }

    /** With fingers people type on the screen, with a mouse on the real keyboard. Programs ask
     *  this too: with a real one Chrome puts the cursor into its address bar by itself. The
     *  keyboard of the desktop draws nothing here either way. */
    private void keyboardOnScreen(boolean fingers) {
        int want = fingers ? 1 : 0;
        if (want == onScreen) return;
        onScreen = want;
        handler.post(() -> Settings.Secure.putInt(context.getContentResolver(),
                Settings.Secure.SHOW_IME_WITH_HARD_KEYBOARD, want));
    }

    private void touch(Win w, int action, int finger, float x, float y) {
        // From KEYS on they are keys and the like, not the user's own fingers.
        if (action == 0 && finger < KEYS) keyboardOnScreen(true);
        long now = SystemClock.uptimeMillis();
        if (action == 3) {
            w.tap = null;
            if (!w.fingers.isEmpty()) touchEvent(w, MotionEvent.ACTION_CANCEL, now);
            w.fingers.clear();
            return;
        }
        if (action == 0) {
            if (w.fingers.isEmpty()) w.touchTime = now;
            w.tap = w.fingers.isEmpty() && finger < KEYS ? new float[] {x, y} : null;
            w.fingers.put(finger, new float[] {x, y});
        }
        float[] p = w.fingers.get(finger);
        if (p == null) return;
        if (action == 2) {
            p[0] = x;
            p[1] = y;
            if (w.tap != null && Math.hypot(x - w.tap[0], y - w.tap[1]) > TAP_DP * w.dpi / 160f) w.tap = null;
            touchEvent(w, MotionEvent.ACTION_MOVE, now);
            return;
        }
        int index = w.fingers.headMap(finger).size() << MotionEvent.ACTION_POINTER_INDEX_SHIFT;
        boolean only = w.fingers.size() == 1;
        if (action == 0) {
            touchEvent(w, only ? MotionEvent.ACTION_DOWN : MotionEvent.ACTION_POINTER_DOWN | index, now);
        } else {
            touchEvent(w, only ? MotionEvent.ACTION_UP : MotionEvent.ACTION_POINTER_UP | index, now);
            w.fingers.remove(finger);
            if (w.tap != null && now - w.touchTime <= TAP_MS) TypingService.tapped(w.tap[0], w.tap[1]);
            w.tap = null;
        }
    }

    private void touchEvent(Win w, int action, long now) {
        int n = w.fingers.size(), i = 0;
        MotionEvent.PointerProperties[] ids = new MotionEvent.PointerProperties[n];
        MotionEvent.PointerCoords[] places = new MotionEvent.PointerCoords[n];
        for (Map.Entry<Integer, float[]> f : w.fingers.entrySet()) {
            ids[i] = pointer(f.getKey(), MotionEvent.TOOL_TYPE_FINGER);
            places[i++] = at(f.getValue()[0], f.getValue()[1], 1);
        }
        inject(w, MotionEvent.obtain(w.touchTime, now, action, n, ids, places, 0, 0, 1, 1, 0, 0,
                InputDevice.SOURCE_TOUCHSCREEN, 0));
    }

    private void back(Win w) {
        long now = SystemClock.uptimeMillis();
        for (int action : new int[] {KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP}) {
            inject(w, new KeyEvent(now, now, action, KeyEvent.KEYCODE_BACK, 0, 0,
                    KeyCharacterMap.VIRTUAL_KEYBOARD, 0, KeyEvent.FLAG_FROM_SYSTEM,
                    InputDevice.SOURCE_KEYBOARD));
        }
    }

    // ---- keyboard layout ------------------------------------------------------------------------

    /** The layout chosen on the desktop is the one Android types with. */
    private void setLayout(int group) {
        layout = group;
        try {
            JSONObject r = FavorBridgeService.sendRpc(new JSONObject().put("type", "get_host_settings"));
            JSONObject data = r == null ? null : r.optJSONObject("data");
            if (data == null) return;
            String[] all = data.optString("layouts", "us").split(",");
            String name = KeyboardLayouts.androidName(all[Math.min(group, all.length - 1)].trim());
            String descriptor = "com.android.inputdevices/"
                    + "com.android.inputdevices.InputDeviceReceiver/keyboard_layout_" + name;
            for (int id : input.getInputDeviceIds()) {
                InputDevice d = input.getInputDevice(id);
                if (d != null && "FavorOS Keyboard".equals(d.getName())) {
                    InputManagerGlobal.getInstance()
                            .setKeyboardLayoutOverrideForInputDevice(d.getIdentifier(), descriptor);
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "layout", e);
        }
    }
}
