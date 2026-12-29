#!/usr/bin/env python3
"""Word lists of the on-screen keyboard: crates/favor-osk/words/LANG.gz

    osk_words.py android DIR OUT          word lists of LatinIME (packages/inputmethods/LatinIME/dictionaries)
    osk_words.py ukrainian COUNTS HUNSPELL RU OUT
        COUNTS   uk_full.txt of github.com/hermitdave/FrequencyWords
        HUNSPELL uk_UA without .aff/.dic, only to leave out what is not a Ukrainian word
        RU       ru_wordlist.combined.gz, whose frequencies are given out by rank

A list is sorted by code points. One word: how many characters it shares with the word before
(128 more: possibly offensive), its frequency 0-255, the other characters in UTF-8, a line feed.
"""
import collections, glob, gzip, os, re, sys

NAMES = {"iw": "he", "nb": "no", "en_US": "en", "pt_PT": "pt"}
SKIP = {"en"}


def write(out, lang, words):
    data = bytearray()
    last = ""
    for word in sorted(words):
        freq, rude = words[word]
        same = len(os.path.commonprefix([last, word]))
        # Neither may look like the end of a line.
        assert same < 128 and 0 <= freq < 256 and "\n" not in word
        data += bytes([same | (128 if rude else 0), freq]) + word[same:].encode() + b"\n"
        last = word
    path = os.path.join(out, lang + ".gz")
    with open(path, "wb") as f, gzip.GzipFile("", "wb", 9, f, 0) as z:
        z.write(data)
    print(lang, len(words), os.path.getsize(path))


def read(path):
    words = {}
    for line in gzip.open(path, "rt"):
        if line.startswith(" word="):
            f = dict(p.split("=", 1) for p in line.strip().split(",") if "=" in p)
            if f.get("not_a_word") != "true" and len(f["word"]) < 48:
                words[f["word"]] = (int(f["f"]), f.get("possibly_offensive") == "true")
    return words


def android(folder, out):
    for path in sorted(glob.glob(folder + "/*_wordlist.combined.gz")):
        lang = os.path.basename(path).split("_wordlist")[0]
        if lang not in SKIP:
            write(out, NAMES.get(lang, lang), read(path))


def speller(base):
    stems = collections.defaultdict(set)
    for line in open(base + ".dic", encoding="utf-8"):
        word, _, flags = line.split()[0].partition("/") if line.strip() else ("", "", "")
        stems[word].update(flags or [""])
    ends = collections.defaultdict(list)
    for line in open(base + ".aff", encoding="utf-8"):
        f = line.split()
        if len(f) >= 5 and f[0] == "SFX":
            add = "" if f[3] == "0" else f[3].split("/")[0]
            ends[add].append((f[1], "" if f[2] == "0" else f[2], re.compile(f[4] + "$")))

    def known(word):
        if word in stems:
            return True
        for i in range(len(word) + 1):
            for flag, strip, cond in ends.get(word[i:], ()):
                stem = word[:i] + strip
                if flag in stems.get(stem, ()) and cond.search(stem):
                    return True
        return False
    return known


def ukrainian(counts, base, ru, out):
    known = speller(base)
    freqs = sorted((f for f, _ in read(ru).values()), reverse=True)
    words = {}
    for line in open(counts, encoding="utf-8"):
        word, _, n = line.strip().rpartition(" ")
        word = word.replace("’", "'").replace("ʼ", "'")
        if int(n) < 3 or word in words or not re.fullmatch(r"[а-щьюяєіїґ]+(['-][а-щьюяєіїґ]+)*", word):
            continue
        name = word[:1].upper() + word[1:]
        w = word if known(word) else name if known(name) else None
        if w and w not in words:
            words[w] = (freqs[min(len(words), len(freqs) - 1)], False)
    write(out, "uk", words)


if __name__ == "__main__":
    {"android": android, "ukrainian": ukrainian}[sys.argv[1]](*sys.argv[2:])
