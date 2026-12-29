# SPDX-License-Identifier: GPL-3.0-or-later
"""Strips of ten pictures for the cards of transitions: the way from the evening to the night, or the two laid
over each other.   ways.py XML_DIR frames.mkv other.svg OUT"""
import concurrent.futures as cf, html, os, subprocess, sys, tempfile, xml.etree.ElementTree as ET
from PIL import Image, ImageStat
SRC, FILM, OTHER, OUT = sys.argv[1:5]
os.makedirs(OUT, exist_ok=True)
env = dict(os.environ, QT_QPA_PLATFORM="offscreen", LC_ALL="C.UTF-8", OMP_NUM_THREADS="2")
HAVE = ("dissolve", "luma", "mix", "slide", "wipe")
def one(path):
    r = ET.parse(path).getroot(); r = r if r.tag == "transition" else r.find("transition")
    if r is None: return path, "no transition"
    tag, id = r.get("tag"), r.get("id") or r.get("tag")
    if id in HAVE or r.get("type") == "audio": return id, "skipped"
    props = {"mlt_service": tag}
    for q in r.iter("parameter"):
        if q.get("name") and q.get("default") is not None and "%" not in q.get("default"):
            v = q.get("default")
            try: v = "%g" % (float(v) / float(q.get("factor") or 1)) if q.get("type") in ("constant", "animated", "keyframe") else v
            except ValueError: pass
            props[q.get("name")] = v
    # A way needs something that moves.
    for q in r.iter("parameter"):
        if q.get("name") in ("0", "position", "progress") and q.get("type") in ("animated", "constant", "keyframe"): props[q.get("name")] = "0=0;24=1"
    with tempfile.TemporaryDirectory() as d:
        body = "".join('<property name="%s">%s</property>' % (html.escape(k), html.escape(v)) for k, v in props.items())
        open(d + "/x.mlt", "w").write('<mlt LC_NUMERIC="C"><profile width="480" height="270" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/><producer id="p" in="0" out="39"><property name="resource">%s</property></producer><producer id="q" in="0" out="39"><property name="resource">%s</property></producer><playlist id="a"><entry producer="p" in="8" out="32"/></playlist><playlist id="b"><entry producer="q" in="8" out="32"/></playlist><tractor id="t" in="0" out="24"><track producer="a"/><track producer="b"/><transition in="0" out="24"><property name="a_track">0</property><property name="b_track">1</property>%s</transition></tractor></mlt>' % (FILM, OTHER, body))
        try: subprocess.run(["/opt/favor-cut/bin/melt", d + "/x.mlt", "-consumer", "avformat:" + d + "/o%03d.png", "an=1", "vcodec=png", "real_time=-1"], env=env, timeout=20, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except subprocess.TimeoutExpired: return id, "too slow"
        got = sorted(f for f in os.listdir(d) if f.endswith(".png"))
        if len(got) < 25: return id, "nothing (%d)" % len(got)
        s = Image.new("RGB", (1600, 90))
        for i in range(10): s.paste(Image.open(d + "/" + got[round(i * 24 / 9)]).convert("RGB").resize((160, 90), Image.LANCZOS), (i * 160, 0))
        if max(ImageStat.Stat(s).stddev) < 8: return id, "empty"
        s.save("%s/way_%s.jpg" % (OUT, id), quality=80, optimize=True)
        return id, "ok"
files = [os.path.join(b, f) for b, _, l in os.walk(SRC) for f in l if f.endswith(".xml")]
with cf.ThreadPoolExecutor(10) as ex:
    for r in ex.map(one, sorted(files)): print(*r, sep="\t", flush=True)
