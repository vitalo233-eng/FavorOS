package ua.pp.favoros.bridge;

/** XKB layout names of the desktop -> layouts of Android's `InputDevices` package. */
final class KeyboardLayouts {
    private static final String[][] NAMES = {
        {"us", "english_us"}, {"gb", "english_uk"}, {"in", "english_india"}, {"ru", "russian"},
        {"ua", "ukrainian"}, {"by", "belarusian"}, {"bg", "bulgarian"}, {"rs", "serbian_cyrillic"},
        {"de", "german"}, {"at", "german"}, {"fr", "french"}, {"be", "belgian"},
        {"ca", "french_ca"}, {"ch", "swiss_german"}, {"es", "spanish"}, {"latam", "spanish_latin"},
        {"it", "italian"}, {"pt", "portuguese"}, {"br", "brazilian"}, {"pl", "polish"},
        {"cz", "czech"}, {"sk", "slovak"}, {"si", "slovenian"}, {"hr", "croatian"},
        {"hu", "hungarian"}, {"ro", "romanian"}, {"tr", "turkish"}, {"gr", "greek"},
        {"il", "hebrew"}, {"ara", "arabic"}, {"ir", "persian"}, {"dk", "danish"},
        {"no", "norwegian"}, {"se", "swedish"}, {"fi", "finnish"}, {"is", "icelandic"},
        {"ee", "estonian"}, {"lv", "latvian"}, {"lt", "lithuanian"}, {"ge", "georgian"},
        {"az", "azerbaijani"}, {"mn", "mongolian"}, {"th", "thai_kedmanee"},
    };

    static String androidName(String xkb) {
        for (String[] n : NAMES) {
            if (n[0].equals(xkb)) return n[1];
        }
        return "english_us";
    }

    private KeyboardLayouts() {
    }
}
