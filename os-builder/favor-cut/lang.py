#!/usr/bin/env python3
"""The name and the languages of Favor Cut.

  lang.py SOURCE            in the source tree of the editor: its own catalogues (po/) say "Favor Cut"
                            and get the strings FavorOS added (strings.tsv, lang/<code>.tsv, i18n/<code>.tsv)
  lang.py SOURCE --code     the same name in the program's code (kept in patches/, for a new version)
  lang.py SOURCE --missing  strings added by FavorOS that strings.tsv does not have, and what the
                            editor's catalogues do not translate into Russian and Ukrainian

The authors of Kdenlive, its site and its file format keep their names."""
import glob
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
I18N = os.path.join(HERE, "..", "..", "i18n")
NAME, OURS = re.compile(r"\bKdenlive\b(?!::)"), "Favor Cut"
KEEP = re.compile(r"authors|made from|kdenlive\.org|kde\.org|funding|donat|getting involved|Kdenlive JSON", re.I)
STR = r'"((?:[^"\\]|\\.)*)"'
MANY = r'((?:"(?:[^"\\]|\\.)*"\s*)+)'
# Languages called differently here and there.
CODES = {"zh": "zh_CN", "zh_Hans": "zh_CN", "zh_Hant": "zh_TW", "no": "nb"}


def entries(path):
    return open(path, encoding="utf-8").read().split("\n\n")


def field(entry, name):
    m = re.search(rf'^{name} ((?:"(?:[^"\\]|\\.)*"\n?)+)', entry, re.M)
    return "".join(re.findall(STR, m.group(1))) if m else None


def rows(path, n):
    out = []
    if os.path.exists(path):
        for line in open(path, encoding="utf-8"):
            if line.strip() and not line.startswith("#"):
                cells = line.rstrip("\n").split("\t")
                if len(cells) >= n:
                    out.append(cells)
    return out


def used(src):
    """(context, text) of the strings in the files FavorOS wrote."""
    out = []
    files = glob.glob(f"{src}/src/favor/*.cpp") + [f"{src}/src/layouts/layoutswitcher.cpp", f"{src}/src/monitor/monitor.cpp", f"{src}/src/mainwindow.cpp",
                                                  f"{src}/src/mainwindow_actions.cpp", f"{src}/src/main.cpp", f"{src}/src/dialogs/Splash.qml",
                                                  f"{src}/src/dialogs/Simplesplash.qml", f"{src}/src/timeline2/view/qml/TrackHead.qml", f"{src}/src/assets/assetpanel.cpp", f"{src}/src/dialogs/settings/kdenlivesettingsdialog.cpp"]
    for f in sorted(files):
        text = open(f, encoding="utf-8").read()
        for m in re.finditer(rf'\bx?i18n\(\s*{MANY}|\bx?i18nc\(\s*{MANY},\s*{MANY}', text):
            joined = ["".join(re.findall(STR, g)) if g is not None else None for g in m.groups()]
            pair = (None, joined[0]) if joined[0] is not None else (joined[1], joined[2])
            if pair not in out:
                out.append(pair)
    if (None, "Neural") not in out:
        out.append((None, "Neural"))  # the group of these effects
    for f in sorted(glob.glob(f"{src}/data/effects/favor_*.xml") + glob.glob(f"{src}/data/transitions/favor_*.xml")):
        for text in re.findall(r"<(?:name|description|paramlistdisplay)>([^<]+)<", open(f, encoding="utf-8").read()):
            if (None, text) not in out:
                out.append((None, text))
    return out


def known(path):
    return {(field(e, "msgctxt"), field(e, "msgid")): field(e, "msgstr") for e in entries(path) if not e.startswith("#~")}


def catalogues(src):
    ours = {((c[3] if len(c) > 3 else "") or None, c[0]): c[1:3] for c in rows(os.path.join(HERE, "strings.tsv"), 3)}
    strings = used(src)
    done = 0
    # The languages of FavorOS that Kdenlive does not have: at least our own words.
    for f in sorted(glob.glob(f"{I18N}/*.tsv")):
        code = os.path.basename(f)[:-4]
        path = f"{src}/po/{CODES.get(code, code)}/kdenlive.po"
        if code not in ("messages", "languages") and not os.path.exists(path):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as out:
                out.write(f'msgid ""\nmsgstr ""\n"Language: {code}\\n"\n"MIME-Version: 1.0\\n"\n'
                          '"Content-Type: text/plain; charset=UTF-8\\n"\n"Content-Transfer-Encoding: 8bit\\n"\n')
    for path in sorted(glob.glob(f"{src}/po/*/kdenlive.po")):
        lang = os.path.basename(os.path.dirname(path))
        out = []
        for e in entries(path):
            if re.search(r"^#~", e, re.M):
                continue  # out of use, and in the way of a new string with the same text
            text = field(e, "msgid") or ""
            if NAME.search(text) and not KEEP.search(text):
                e = "\n".join(l if l.startswith("#") else NAME.sub(OURS, l) for l in e.split("\n"))
            out.append(e)
        there = {(field(e, "msgctxt"), field(e, "msgid")): i for i, e in enumerate(out) if not e.startswith("#~")}
        code = next((k for k, v in CODES.items() if v == lang and os.path.exists(f"{I18N}/{k}.tsv")), lang)
        words = dict(r[:2] for r in rows(f"{I18N}/{code}.tsv", 2))
        named = {((r[2] if len(r) > 2 else "") or None, r[0]): r[1] for r in rows(os.path.join(HERE, "lang", f"{lang}.tsv"), 2)}
        plain = {field(e, "msgid"): field(e, "msgstr") for e in out if not field(e, "msgctxt") and "fuzzy" not in e.split("msgid")[0]}
        for context, text in strings:
            row = ours.get((context, text)) or ours.get((None, text))
            mine = row[0] if row and lang == "ru" else row[1] if row and lang == "uk" else None
            mine = mine or named.get((context, text)) or named.get((None, text))
            mine = mine or (words.get(text) if row else None)  # our list is above the editor's own translations
            t = mine or words.get(text) or plain.get(text)
            at = there.get((context, text))
            if not t or (at is not None and field(out[at], "msgstr") and not mine and "fuzzy" not in out[at].split("msgid")[0]):
                continue
            entry = (f'msgctxt "{context}"\n' if context else "") + f'msgid "{text}"\nmsgstr "{t}"'
            if at is None:
                out.append(entry + "\n")
            else:
                out[at] = entry
            done += 1
        open(path, "w", encoding="utf-8").write("\n\n".join(x.strip("\n") for x in out if x.strip()) + "\n")
    print(f"catalogues: {done} strings of FavorOS")


def code(src):
    texts = [t for (_, t) in known(f"{src}/po/ru/kdenlive.po") if t and "Kdenlive" in t]
    texts = [t for t in texts if not KEEP.search(t)]
    n = 0
    for path in glob.glob(f"{src}/src/**/*", recursive=True):
        if not path.endswith((".cpp", ".h", ".hpp", ".qml", ".ui")):
            continue
        old = open(path, encoding="utf-8").read()
        if path.endswith(".ui"):
            plain = lambda s: s.replace("&quot;", '\\"').replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
            new = re.sub(r"(<string[^>]*>)([^<]*)(</string>)",
                         lambda m: m.group(1) + NAME.sub(OURS, m.group(2)) + m.group(3)
                         if any(plain(m.group(2)).split("\n")[0] in t for t in texts) else m.group(0), old)
        else:
            new = re.sub(STR, lambda m: '"' + NAME.sub(OURS, m.group(1)) + '"'
                         if NAME.search(m.group(1)) and any(m.group(1) in t for t in texts) and len(m.group(1)) > 8 else m.group(0), old)
            new = re.sub(r'i18n\("Kdenlive"\)', f'i18n("{OURS}")', new)
        if new != old:
            open(path, "w", encoding="utf-8").write(new)
            n += 1
    print(f"code: {n} files")


def missing(src):
    ours = {((c[3] if len(c) > 3 else "") or None, c[0]) for c in rows(os.path.join(HERE, "strings.tsv"), 3)}
    ru = known(f"{src}/po/ru/kdenlive.po")
    for context, text in used(src):
        if not ours & {(context, text), (None, text)} and not ru.get((context, text)):
            print("added:", text)
    for lang in ("ru", "uk"):
        rest = [k[1] for k, v in known(f"{src}/po/{lang}/kdenlive.po").items() if k[1] and v == ""]
        print(f"{lang}: {len(rest)} of {len(known(f'{src}/po/{lang}/kdenlive.po'))} without a translation")


if __name__ == "__main__":
    src = sys.argv[1]
    if "--missing" in sys.argv:
        missing(src)
    elif "--code" in sys.argv:
        code(src)
    else:
        catalogues(src)
