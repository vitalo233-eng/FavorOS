#!/usr/bin/env python3
"""Builds gettext catalogues for a crate from <crate>/po/translations.tsv.

TSV columns: msgid, ru, uk (tab separated, '#' comments). Every @tr("...") string found in
<crate>/ui/*.slint must be present; missing ones are listed and the script exits with 1.
Usage: tools/po.py crates/favor-settings
"""
import os, re, sys, glob

crate = sys.argv[1].rstrip("/")
name = os.path.basename(crate)
rows = {}
for line in open(os.path.join(crate, "po", "translations.tsv"), encoding="utf-8"):
    line = line.rstrip("\n")
    if not line or line.startswith("#"):
        continue
    parts = line.split("\t")
    if len(parts) != 3:
        sys.exit(f"bad line: {line!r}")
    rows[parts[0]] = (parts[1], parts[2])

ids = []
for f in sorted(glob.glob(os.path.join(crate, "ui", "**", "*.slint"), recursive=True)):
    for m in re.finditer(r'@tr\("((?:[^"\\]|\\.)*)"', open(f, encoding="utf-8").read()):
        if m.group(1) not in ids:
            ids.append(m.group(1))
missing = [i for i in ids if i not in rows]
if missing:
    print("missing translations:")
    for m in missing:
        print(f"  {m}")
    sys.exit(1)

def esc(s):
    return s.replace("\\", "\\\\").replace('"', '\\"')

for col, lang in ((0, "ru"), (1, "uk")):
    d = os.path.join(crate, "po", lang, "LC_MESSAGES")
    os.makedirs(d, exist_ok=True)
    out = ['msgid ""', 'msgstr ""', '"Content-Type: text/plain; charset=UTF-8\\n"', f'"Language: {lang}\\n"', ""]
    for i in ids:
        out += [f'msgid "{i}"', f'msgstr "{esc(rows[i][col])}"', ""]
    open(os.path.join(d, f"{name}.po"), "w", encoding="utf-8").write("\n".join(out))
print(f"{name}: {len(ids)} strings, ru+uk written")
