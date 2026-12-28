#!/usr/bin/env python3
"""Generates crates/favor-ui/data/countries.tsv: the countries of iso3166.tab in every language of
the interface (Unicode CLDR, from the system's ICU library).   python3 tools/countries.py"""
import ctypes
import glob
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
lib = sorted(glob.glob("/usr/lib/*/libicuuc.so.[0-9]*"), key=len)[0]
name_of = getattr(ctypes.CDLL(lib), "uloc_getDisplayCountry_" + re.search(r"\.so\.(\d+)", lib)[1])
name_of.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_int32, ctypes.POINTER(ctypes.c_int)]


def name(code, lang):
    buf, err = (ctypes.c_uint16 * 200)(), ctypes.c_int(0)
    n = name_of(f"und_{code}".encode(), lang.encode(), buf, 200, ctypes.byref(err))
    if err.value > 0:
        raise SystemExit(f"{code} {lang}: ICU error {err.value}")
    return bytes(buf)[: 2 * n].decode("utf-16-le")


langs = [l.split("\t")[0] for l in (ROOT / "i18n/languages.tsv").read_text().splitlines() if l and l[0] != "#"]
codes = [l.split("\t")[0] for l in Path("/usr/share/zoneinfo/iso3166.tab").read_text().splitlines() if l and l[0] != "#"]
icu = {"zh_CN": "zh_Hans", "zh_TW": "zh_Hant", "pt": "pt_PT", "nb": "nb"}
rows = ["\t".join(["code", *langs])]
rows += ["\t".join([c, *(name(c, icu.get(l, l)) for l in langs)]) for c in codes]
out = ROOT / "crates/favor-ui/data/countries.tsv"
out.write_text("\n".join(rows) + "\n")
print(len(codes), "countries,", len(langs), "languages ->", out)
