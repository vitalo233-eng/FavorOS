package ua.pp.favoros.bridge;

import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.util.Log;

import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;

/**
 * Whether a program brings a 3D engine of its own. Many games and graphics tests say nothing about
 * themselves in their manifest, but their native libraries cannot hide it.
 */
final class Engines {
    private static final String TAG = "FavorEngines";
    /** Change it with the rules below: programs are then looked at anew. */
    private static final int RULES = 1;
    private static final String[] KNOWN = {
        "libunity.so", "libUE4.so", "libUnreal.so", "libgodot_android.so", "libgdx.so",
    };
    /** Drawing models and computing on the card, both by the program itself. */
    private static final byte[][] DRAWS = {ascii("vkCmdDrawIndexed"), ascii("vkCmdDispatch")};
    /** The same commands inside toolkits that draw pages, browsers and maps. */
    private static final byte[][] PAGES = {
        ascii("SkSL"), ascii("flutter"), ascii("impeller"), ascii("chromium"), ascii("maplibre"), ascii("mapbox"),
    };
    private static final int OVERLAP = 32;

    private Engines() {}

    /** Reads the program the first time and after its updates; otherwise what was found then. */
    static boolean has(Context context, ApplicationInfo ai, PackageInfo pi) {
        if ((ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0) return false;
        SharedPreferences found = context.getSharedPreferences("engines", Context.MODE_PRIVATE);
        String state = RULES + ":" + pi.getLongVersionCode() + ":" + pi.lastUpdateTime + ":";
        String known = found.getString(ai.packageName, "");
        if (known.startsWith(state)) return known.endsWith("1");
        long began = System.nanoTime();
        boolean has;
        try {
            has = look(ai);
        } catch (IOException | RuntimeException e) {
            Log.w(TAG, ai.packageName, e);
            return false;
        }
        Log.i(TAG, ai.packageName + ": " + (has ? "3D engine" : "none") + ", " + (System.nanoTime() - began) / 1_000_000 + " ms");
        found.edit().putString(ai.packageName, state + (has ? "1" : "0")).apply();
        return has;
    }

    private static boolean look(ApplicationInfo ai) throws IOException {
        List<String> files = new ArrayList<>();
        files.add(ai.sourceDir);
        if (ai.splitSourceDirs != null) Collections.addAll(files, ai.splitSourceDirs);
        for (String file : files) {
            try (ZipFile zip = new ZipFile(file)) {
                List<ZipEntry> libraries = new ArrayList<>();
                for (ZipEntry e : Collections.list(zip.entries())) {
                    // One processor is enough: the others get the same code.
                    if (e.getName().startsWith("lib/") && e.getName().endsWith(".so")) libraries.add(e);
                }
                String folder = folder(libraries);
                for (ZipEntry e : libraries) {
                    for (String name : KNOWN) if (e.getName().endsWith("/" + name)) return true;
                }
                for (ZipEntry e : libraries) {
                    if (!e.getName().startsWith(folder)) continue;
                    try (InputStream in = zip.getInputStream(e)) {
                        if (draws(in)) return true;
                    }
                }
            }
        }
        return false;
    }

    private static String folder(List<ZipEntry> libraries) {
        for (String abi : new String[] {"lib/x86_64/", "lib/arm64-v8a/", "lib/x86/", "lib/armeabi-v7a/"}) {
            for (ZipEntry e : libraries) if (e.getName().startsWith(abi)) return abi;
        }
        return "lib/";
    }

    private static boolean draws(InputStream in) throws IOException {
        byte[] part = new byte[1 << 18];
        boolean[] seen = new boolean[DRAWS.length];
        int kept = 0;
        while (true) {
            int n = in.read(part, kept, part.length - kept);
            if (n < 0) break;
            int size = kept + n;
            for (byte[] page : PAGES) if (find(part, size, page)) return false;
            for (int i = 0; i < DRAWS.length; i++) seen[i] |= !seen[i] && find(part, size, DRAWS[i]);
            // A word may be cut in two by the end of the part.
            kept = Math.min(OVERLAP, size);
            System.arraycopy(part, size - kept, part, 0, kept);
        }
        for (boolean s : seen) if (!s) return false;
        return true;
    }

    /** Looks at every n-th byte only, n being the length of the word. */
    private static boolean find(byte[] in, int size, byte[] word) {
        int last = word.length - 1;
        int[] skip = SKIPS.computeIfAbsent(word, Engines::skips);
        for (int end = last; end < size; end += skip[in[end] & 0xff]) {
            int i = last;
            while (in[end - last + i] == word[i]) if (--i < 0) return true;
        }
        return false;
    }

    private static final Map<byte[], int[]> SKIPS = new ConcurrentHashMap<>();

    private static int[] skips(byte[] word) {
        int[] skip = new int[256];
        Arrays.fill(skip, word.length);
        for (int i = 0; i < word.length - 1; i++) skip[word[i] & 0xff] = word.length - 1 - i;
        return skip;
    }

    private static byte[] ascii(String s) {
        return s.getBytes(StandardCharsets.US_ASCII);
    }
}
