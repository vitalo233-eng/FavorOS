#!/usr/bin/env python3
"""FavorOS translations: one catalogue per language for every app and system message.

Layout
  i18n/languages.tsv          interface languages (code, locale, native name, English name, XKB, rtl)
  i18n/messages.tsv           every source string (English) and where it is used — generated
  i18n/<code>.tsv             translations: English source <TAB> translation (strings as written in
                              the source code, e.g. \\n and \\" stay escaped)
  i18n/<code>/<crate>.tsv     optional per-app overrides where a word needs another meaning
  i18n/cldr/<code>.tsv        month/day names, date patterns, time zone names (Unicode CLDR via
                              Babel) — generated, never edited by hand

Commands
  python3 tools/i18n.py extract      refresh i18n/messages.tsv from the sources
  python3 tools/i18n.py cldr         regenerate i18n/cldr/*.tsv (needs python3-babel)
  python3 tools/i18n.py build [crate…]   write crates/*/po/<code>/LC_MESSAGES/<crate>.po for every language,
                                     and the names in the menu entries and of the browser
  python3 tools/i18n.py stats        translated share per language
  python3 tools/i18n.py check        placeholders and tabs in translations (exit 1 on errors)
  python3 tools/i18n.py missing <code>   write i18n/todo/<code>.tsv with untranslated strings
"""
import glob
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
I18N = os.path.join(ROOT, "i18n")
LIT = r'"((?:[^"\\]|\\.)*)"'


def languages():
    out = []
    for line in open(os.path.join(I18N, "languages.tsv"), encoding="utf-8"):
        if line.startswith("#") or not line.strip():
            continue
        f = line.rstrip("\n").split("\t")
        out.append(f)
    return out


def read_tsv(path):
    rows = {}
    if not os.path.exists(path):
        return rows
    for line in open(path, encoding="utf-8"):
        line = line.rstrip("\n")
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) < 2:
            continue
        rows[parts[0]] = parts[1]
    return rows


def write_tsv(path, rows, header):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(header.rstrip("\n") + "\n")
        for k in sorted(rows, key=lambda s: s.lower()):
            f.write(f"{k}\t{rows[k]}\n")


def crates():
    return sorted(os.path.basename(os.path.dirname(p)) for p in glob.glob(os.path.join(ROOT, "crates/*/Cargo.toml")))


def slint_ids(crate):
    ids = []
    for f in sorted(glob.glob(os.path.join(ROOT, "crates", crate, "ui", "**", "*.slint"), recursive=True)):
        if f.endswith("gallery.slint"):
            continue
        for m in re.finditer(r'@tr\(' + LIT, open(f, encoding="utf-8").read()):
            if m.group(1) not in ids:
                ids.append(m.group(1))
    return ids


def skip_ws(s, i):
    while True:
        while i < len(s) and s[i] in " \t\r\n":
            i += 1
        if s.startswith("//", i):
            i = s.index("\n", i)
            continue
        return i


def read_lit(s, i):
    if s[i] != '"':
        raise ValueError
    j = i + 1
    while s[j] != '"':
        j += 2 if s[j] == "\\" else 1
    return s[i + 1:j], j + 1


TABLE = re.compile(r"^[ \t]*// i18n: table ([a-z,\-]+)[ \t]*$", re.M)


def table_triples(s):
    """Rows of a table marked `// i18n: table <cols>` right above it. <cols> names the string
    literals of one row in order, each `en`, `ru`, `uk` or `-` (a code or other non-text column);
    the table ends at the first line starting with `];`. Rows are one line each."""
    out = []
    for m in TABLE.finditer(s):
        cols = m.group(1).split(",")
        assert {"en", "ru", "uk"} <= set(cols), m.group(0)
        for line in s[m.end():].split("\n")[1:]:
            if line.lstrip().startswith("];"):
                break
            lits = [x.replace("\n", "\\n") for x in re.findall(LIT, line)]
            if len(lits) == len(cols):
                row = dict(zip(cols, lits))
                out.append((row["ru"], row["en"], row["uk"]))
    return out


def rust_triples(crate):
    """(ru, en, uk) of every tr!(…) and pick(…) call in a crate's Rust sources."""
    out = []
    for f in sorted(glob.glob(os.path.join(ROOT, "crates", crate, "src", "**", "*.rs"), recursive=True)):
        s = open(f, encoding="utf-8").read()
        for m in re.finditer(r'(?:\btr!|\bpick|\bpick_in|\btr_in|\btr)\(', s):
            i = m.end()
            try:
                lits = []
                if m.group(0).startswith(("pick_in", "tr_in")):
                    # pick_in(lang, "ru", "en", "uk"): skip the language argument.
                    i = s.index(",", i) + 1
                i = skip_ws(s, i)
                for k in range(3):
                    lit, i = read_lit(s, i)
                    lits.append(lit)
                    i = skip_ws(s, i)
                    if k < 2:
                        if s[i] != ",":
                            raise ValueError
                        i = skip_ws(s, i + 1)
            except (ValueError, IndexError):
                continue
            # Rust line continuations ("…\\<newline>   …") and raw newlines.
            lits = [re.sub(r"\\\n\s*", "", l).replace("\n", "\\n") for l in lits]
            out.append(tuple(lits))
        out += table_triples(s)
    return out


def legacy_rows(crate):
    p = os.path.join(ROOT, "crates", crate, "po", "translations.tsv")
    rows = {}
    if os.path.exists(p):
        for line in open(p, encoding="utf-8"):
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) == 3:
                rows[parts[0]] = (parts[1], parts[2])
    return rows


def cmd_migrate():
    """One-off: crate translations.tsv + Rust literals → i18n/ru.tsv, i18n/uk.tsv (+ overrides)."""
    glob_ru, glob_uk, over = {}, {}, {}
    for c in crates():
        for k, (ru, uk) in legacy_rows(c).items():
            for g, v, lang in ((glob_ru, ru, "ru"), (glob_uk, uk, "uk")):
                if k not in g:
                    g[k] = v
                elif g[k] != v:
                    over.setdefault((lang, c), {})[k] = v
        for ru, en, uk in rust_triples(c):
            glob_ru.setdefault(en, ru)
            glob_uk.setdefault(en, uk)
    head = "# English source\ttranslation"
    write_tsv(os.path.join(I18N, "ru.tsv"), glob_ru, head)
    write_tsv(os.path.join(I18N, "uk.tsv"), glob_uk, head)
    for (lang, c), rows in over.items():
        write_tsv(os.path.join(I18N, lang, f"{c}.tsv"), rows, head + f" — {c} only")
    print(f"ru {len(glob_ru)}, uk {len(glob_uk)}, overrides {sum(len(r) for r in over.values())}")


DESKTOP = os.path.join(ROOT, "config", "applications")
BROWSER = os.path.join(ROOT, "os-builder", "browser")
CUT = os.path.join(ROOT, "os-builder", "favor-cut")


def desktop_files():
    """Menu entries: path → lines."""
    files = sorted(glob.glob(os.path.join(DESKTOP, "*.desktop"))) + [os.path.join(BROWSER, "favor-browser.desktop"), os.path.join(CUT, "favor-cut.desktop")]
    return {f: open(f, encoding="utf-8").read().splitlines() for f in files}


def desktop_groups(lines):
    """The groups of a menu entry (the program, then its actions), each with its header."""
    groups = [[]]
    for l in lines:
        if l.startswith("[") and groups[-1]:
            groups.append([])
        groups[-1].append(l)
    return groups


def browser_triples():
    """(ru, en, uk) of the strings FavorOS added to its browser."""
    for line in open(os.path.join(BROWSER, "strings.tsv"), encoding="utf-8"):
        if line.strip() and not line.startswith("#"):
            en, ru, uk = line.rstrip("\n").split("\t")
            yield ru, en, uk


def cut_triples():
    """(ru, en, uk) of the strings FavorOS added to its video editor (lang.py puts them into its catalogues)."""
    for line in open(os.path.join(CUT, "strings.tsv"), encoding="utf-8"):
        if line.strip() and not line.startswith("#"):
            en, ru, uk = line.rstrip("\n").split("\t")[:3]
            yield ru, en, uk


def desktop_texts():
    """(English, language or None, text) of every name and description in the menu entries."""
    for lines in desktop_files().values():
        for group in desktop_groups(lines):
            kv = dict(l.split("=", 1) for l in group if "=" in l)
            for key in ("Name", "GenericName", "Comment"):
                if kv.get(key):
                    yield kv[key], None, kv[key]
                    for lang in ("ru", "uk"):
                        if kv.get(f"{key}[{lang}]"):
                            yield kv[key], lang, kv[f"{key}[{lang}]"]


def build_desktop():
    cats = {l[0]: read_tsv(os.path.join(I18N, f"{l[0]}.tsv")) for l in languages() if l[0] != "en"}
    for path, lines in desktop_files().items():
        out = []
        for group in desktop_groups(lines):
            kv = dict(l.split("=", 1) for l in group if "=" in l)
            for l in group:
                key = l.split("=", 1)[0]
                if re.match(r"(Name|GenericName|Comment)\[", key):
                    continue
                out.append(l)
                if key in ("Name", "GenericName", "Comment"):
                    for lang, cat in cats.items():
                        # Russian and Ukrainian are written in the entry itself.
                        t = kv.get(f"{key}[{lang}]") if lang in ("ru", "uk") else None
                        t = t or cat.get(kv[key])
                        if t:
                            out.append(f"{key}[{lang}]={t}")
        open(path, "w", encoding="utf-8").write("\n".join(out) + "\n")
    print(f"menu entries: {len(desktop_files())}")


def build_browser():
    """The strings of the browser as a C++ table: English first, then every language."""
    rows = [("en", [en for _, en, _ in browser_triples()])]
    for l in languages():
        if l[0] != "en":
            cat = read_tsv(os.path.join(I18N, f"{l[0]}.tsv"))
            rows.append((l[0].replace("_", "-"), [cat.get(en, "") for en in rows[0][1]]))
    with open(os.path.join(BROWSER, "overlay/favor/common/text_table.inc"), "w", encoding="utf-8") as f:
        f.write("// Generated by tools/i18n.py build from os-builder/browser/strings.tsv.\n")
        for code, texts in rows:
            f.write('{"%s", {%s}},\n' % (code, ", ".join('"%s"' % po_escape(t) for t in texts)))
    print(f"browser: {len(rows[0][1])} strings x {len(rows) - 1} languages")


def all_messages():
    """msgid → set of 'crate:ui' / 'crate:rust'."""
    used = {}
    for c in crates():
        for i in slint_ids(c):
            used.setdefault(i, set()).add(f"{c}:ui")
        for _, en, _ in rust_triples(c):
            used.setdefault(en, set()).add(f"{c}:rust")
    for en, lang, _ in desktop_texts():
        if lang is None:
            used.setdefault(en, set()).add("menu")
    for _, en, _ in browser_triples():
        used.setdefault(en, set()).add("favor-browser")
    for _, en, _ in cut_triples():
        used.setdefault(en, set()).add("favor-cut")
    return used


def sync_inline():
    """Russian and Ukrainian written inline in tr!/pick calls are the source of truth: copy them
    into i18n/ru.tsv and i18n/uk.tsv."""
    head = "# English source\ttranslation"
    used = all_messages()
    slint_all = {i for c in crates() for i in slint_ids(c)}
    for col, lang in ((0, "ru"), (2, "uk")):
        p = os.path.join(I18N, f"{lang}.tsv")
        cat = {k: v for k, v in read_tsv(p).items() if k in used}
        for c in crates():
            for t in rust_triples(c):
                # A word that an @tr in .slint already translates differently (a verb instead of
                # a noun, another case): the Rust code keeps its inline text, the .po keeps its own.
                if t[1] in slint_all and cat.get(t[1], t[col]) != t[col]:
                    continue
                cat[t[1]] = t[col]
        for en, l, text in desktop_texts():
            if l == lang:
                cat.setdefault(en, text)
        for t in browser_triples():
            cat[t[1]] = t[col]
        for t in cut_triples():
            cat.setdefault(t[1], t[col])  # the same word means something else elsewhere
        write_tsv(p, cat, head)


def cmd_extract():
    sync_inline()
    used = all_messages()
    with open(os.path.join(I18N, "messages.tsv"), "w", encoding="utf-8") as f:
        f.write("# English source\twhere it is used  (generated by tools/i18n.py extract)\n")
        for k in sorted(used, key=lambda s: s.lower()):
            f.write(f"{k}\t{', '.join(sorted(used[k]))}\n")
    print(f"{len(used)} strings -> i18n/messages.tsv")


def po_escape(s):
    # Sources are already escaped like C strings; only bare quotes would break the .po line.
    return re.sub(r'(?<!\\)"', '\\"', s)


def cmd_build(only=None):
    langs = [l[0] for l in languages() if l[0] != "en"]
    for c in crates():
        if only and c not in only:
            continue
        ids = slint_ids(c)
        if not ids or not os.path.isdir(os.path.join(ROOT, "crates", c, "po")):
            continue
        for lang in langs:
            cat = read_tsv(os.path.join(I18N, f"{lang}.tsv"))
            cat.update(read_tsv(os.path.join(I18N, lang, f"{c}.tsv")))
            d = os.path.join(ROOT, "crates", c, "po", lang, "LC_MESSAGES")
            os.makedirs(d, exist_ok=True)
            out = ['msgid ""', 'msgstr ""', '"Content-Type: text/plain; charset=UTF-8\\n"', f'"Language: {lang}\\n"', ""]
            for i in ids:
                out += [f'msgid "{i}"', f'msgstr "{po_escape(cat.get(i, ""))}"', ""]
            open(os.path.join(d, f"{c}.po"), "w", encoding="utf-8").write("\n".join(out))
        print(f"{c}: {len(ids)} strings x {len(langs)} languages")
    if not only:
        build_desktop()
        build_browser()


PH = re.compile(r"\{[^{}]*\}")


def cmd_check():
    errors = 0
    msgs = all_messages()
    for l in languages():
        if l[0] == "en":
            continue
        cat = read_tsv(os.path.join(I18N, f"{l[0]}.tsv"))
        for k, v in cat.items():
            if k not in msgs or not v:
                continue
            if sorted(PH.findall(k)) != sorted(PH.findall(v)):
                print(f"{l[0]}: placeholders differ: {k!r} -> {v!r}")
                errors += 1
    sys.exit(1 if errors else 0)


def cmd_stats():
    msgs = all_messages()
    for l in languages():
        if l[0] == "en":
            continue
        cat = read_tsv(os.path.join(I18N, f"{l[0]}.tsv"))
        done = sum(1 for k in msgs if cat.get(k))
        print(f"{l[0]:6} {l[2]:22} {done:5}/{len(msgs)}  {100 * done // max(1, len(msgs))}%")


def cmd_missing(code):
    msgs = all_messages()
    cat = read_tsv(os.path.join(I18N, f"{code}.tsv"))
    todo = {k: "" for k in msgs if not cat.get(k)}
    p = os.path.join(I18N, "todo", f"{code}.tsv")
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w", encoding="utf-8") as f:
        f.write("# English source\ttranslation (fill in)\n")
        for k in sorted(todo, key=lambda s: s.lower()):
            f.write(f"{k}\t\n")
    print(f"{len(todo)} -> {p}")


def cmd_cldr():
    from datetime import date, datetime
    from zoneinfo import ZoneInfo
    from babel import Locale
    from babel.dates import format_skeleton, get_day_names, get_month_names, get_timezone_location

    zones = []
    for line in open("/usr/share/zoneinfo/zone1970.tab"):
        if line.startswith("#") or not line.strip():
            continue
        codes, _, zone = line.split("\t")[:3]
        zones.append((zone.strip(), codes.split(",")[0]))
    sample = datetime(2026, 12, 8, 14, 5)  # Tuesday

    from babel.dates import match_skeleton

    def pattern(skel, loc):
        """CLDR pattern for a skeleton (widths widened like ICU) with placeholders:
        {weekday} {weekday_abbr} {month} {month_sa} {month_abbr} {month_num} {day} {year}."""
        key = match_skeleton(skel, loc.datetime_skeletons) or skel
        pat = str(loc.datetime_skeletons[key].pattern) if key in loc.datetime_skeletons else skel
        want_e = skel.count("E")
        want_m = max(skel.count("M"), skel.count("L"))
        out, i = [], 0
        while i < len(pat):
            c = pat[i]
            if c == "'":
                j = pat.index("'", i + 1) if "'" in pat[i + 1:] else len(pat)
                out.append(pat[i + 1:j] or "'")
                i = j + 1
                continue
            if c.isalpha():
                j = i
                while j < len(pat) and pat[j] == c:
                    j += 1
                n = j - i
                if c in "Ec":
                    out.append("{weekday}" if max(n, want_e) >= 4 else "{weekday_abbr}")
                elif c in "ML":
                    if n <= 2:
                        out.append("{month_num}")
                    else:
                        w = max(n, want_m)
                        out.append(("{month_sa}" if c == "L" else "{month}") if w >= 4 else "{month_abbr}")
                elif c == "d":
                    out.append("{day}")
                elif c == "y":
                    out.append("{year}")
                elif c == "G":
                    pass
                else:
                    out.append(pat[i:j])
                i = j
                continue
            out.append(c)
            i += 1
        return "".join(out).strip()

    for l in languages():
        code = l[0]
        loc = Locale.parse({"zh_CN": "zh_Hans_CN", "zh_TW": "zh_Hant_TW"}.get(code, code))
        rows = {}
        mon_fmt = get_month_names("wide", "format", loc)
        mon_sa = get_month_names("wide", "stand-alone", loc)
        mon_abbr = get_month_names("abbreviated", "format", loc)
        day_fmt = get_day_names("wide", "format", loc)
        day_sa = get_day_names("abbreviated", "stand-alone", loc)
        day_short = get_day_names("short", "stand-alone", loc)
        for m in range(1, 13):
            rows[f"@month.{m}"] = mon_sa[m]
            rows[f"@month_fmt.{m}"] = mon_fmt[m]
            rows[f"@month_abbr.{m}"] = mon_abbr[m]
        for d in range(7):  # 0 = Monday
            rows[f"@day.{d}"] = day_fmt[d]
            rows[f"@day_abbr.{d}"] = day_sa[d]
            rows[f"@day_short.{d}"] = day_short[d]
        rows["@pattern.long_date"] = pattern("MMMMEEEEd", loc)
        rows["@pattern.full_date"] = pattern("yMMMMEEEEd", loc)
        rows["@pattern.short_date"] = pattern("MMMEd", loc)
        rows["@pattern.month_year"] = pattern("yMMMM", loc)
        day_abbr_fmt = get_day_names("abbreviated", "format", loc)
        for d in range(7):
            rows[f"@day_abbr_fmt.{d}"] = day_abbr_fmt[d]
        # Week data depends on the country: ja_JP starts on Sunday, ja alone would not.
        try:
            rows["@decimal"] = loc.number_symbols["latn"]["decimal"]
        except (KeyError, TypeError):
            rows["@decimal"] = loc.number_symbols.get("decimal", ".")
        rows["@first_day"] = str(Locale.parse(l[1]).first_week_day)
        for zone, cc in zones:
            city = get_timezone_location(zone, locale=loc, return_city=True)
            country = loc.territories.get(cc, cc)
            rows[f"@zone.{zone}"] = city if city == country else f"{city}, {country}"
        rows["@zone.UTC"] = "UTC"
        write_tsv(os.path.join(I18N, "cldr", f"{code}.tsv"), rows, "# key\tvalue  (Unicode CLDR via Babel — generated by tools/i18n.py cldr)")
    print("cldr written")


if __name__ == "__main__":
    a = sys.argv[1:] or ["stats"]
    {"migrate": lambda: cmd_migrate(), "extract": lambda: cmd_extract(), "build": lambda: cmd_build(a[1:] or None),
     "stats": lambda: cmd_stats(), "check": lambda: cmd_check(), "cldr": lambda: cmd_cldr(),
     "missing": lambda: cmd_missing(a[1])}[a[0]]()
