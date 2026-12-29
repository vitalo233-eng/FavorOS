# SPDX-License-Identifier: GPL-3.0-or-later
"""Pictures for the cards of effects: each effect is put on the same film by melt, one process for each, so one that
fails harms nothing. An effect that does nothing as it comes is shown with one of its values turned up.
  render.py effects.tsv frames.mkv OUT"""
import concurrent.futures as cf, html, os, subprocess, sys, tempfile
from PIL import Image, ImageChops, ImageStat
TSV, FILM, OUT = sys.argv[1:4]
os.makedirs(OUT, exist_ok=True)
env = dict(os.environ, QT_QPA_PLATFORM="offscreen", LC_ALL="C.UTF-8", OMP_NUM_THREADS="2")
fx, params = {}, {}
for l in open(TSV, encoding="utf-8"):
    f = l.rstrip("\n").split("\t")
    if f[0] == "effect": fx[f[1]] = [p.split("=", 1) for p in f[3:]]
    elif f[0] == "param": params.setdefault(f[1], []).append((f[2:] + [""] * 7)[:7])
SKIP = ("in", "out", "disable", "kdenlive_ix", "kdenlive:collapsed", "internal_added", "mlt_type")
def run(props, name):
    with tempfile.TemporaryDirectory() as d:
        body = "".join('<property name="%s">%s</property>' % (html.escape(k), html.escape(v)) for k, v in props if k not in SKIP)
        x = '<mlt LC_NUMERIC="C"><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/><producer id="p" in="0" out="39"><property name="resource">%s</property>%s</producer><producer id="q" in="0" out="39"><property name="resource">%s</property></producer><playlist id="a"><entry producer="q" in="8" out="20"/></playlist><playlist id="b"><entry producer="p" in="8" out="20"/></playlist><tractor id="t" in="0" out="12"><track producer="a"/><track producer="b"/><transition in="0" out="12"><property name="a_track">0</property><property name="b_track">1</property><property name="mlt_service">qtblend</property></transition></tractor></mlt>' % (FILM, "<filter>%s</filter>" % body if props else "", os.path.dirname(FILM) + "/../still/other.svg")
        open(d + "/x.mlt", "w").write(x)
        try: subprocess.run(["/opt/favor-cut/bin/melt", d + "/x.mlt", "-consumer", "avformat:" + d + "/o%03d.png", "an=1", "vcodec=png", "real_time=-1", "terminate_on_pause=1"], env=env, timeout=25, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except subprocess.TimeoutExpired: return None
        got = sorted(f for f in os.listdir(d) if f.endswith(".png"))
        return Image.open(d + "/" + got[-1]).convert("RGB") if len(got) > 10 else None
base = run([], "source"); base.save(OUT + "/_source.png")
def far(im): return sum(ImageStat.Stat(ImageChops.difference(im, base)).mean) / 3
def dull(im): return max(ImageStat.Stat(im).stddev) < 9
# What shows best what these are for; as they come they change nothing.
OWN = {
    "favor_grade": {"grade": "lift:-0.02|0|0.09 gain:1.18|1.02|0.80 contrast:1.25 sat:62"},
    "crop": {"left": "90", "right": "90", "top": "40", "bottom": "40"},
    "lift_gamma_gain": {"lift_r": "0", "lift_g": "0.02", "lift_b": "0.12", "gain_r": "1.3", "gain_g": "1.05", "gain_b": "0.7"},
    "avfilter.huesaturation": {"av.hue": "60", "av.saturation": "0.4"},
    "avfilter.drawgrid": {"av.width": "80", "av.height": "60", "av.thickness": "2", "av.color": "0xffffffaa", "av.x": "0", "av.y": "0"},
    "avfilter.drawbox": {"av.x": "110", "av.y": "20", "av.width": "150", "av.height": "250", "av.thickness": "5", "av.color": "0x37b6f0ff"},
    "avfilter.colorcontrast": {"av.rc": "0.8", "av.gm": "-0.7", "av.by": "0.7", "av.rcw": "1", "av.gmw": "1", "av.byw": "1"},
    "avfilter.curves": {"av.preset": "cross_process"},
}
def one(id):
    old = "%s/%s.webp" % (OUT, id.replace("/", "_"))
    if os.path.exists(old): os.remove(old)
    if id in OWN:
        im = run([[k, v] for k, v in fx[id] if k not in OWN[id]] + [[k, v] for k, v in OWN[id].items()], id)
        if im is not None and far(im) > 1.2:
            im.resize((320, 180), Image.LANCZOS).save("%s/%s.webp" % (OUT, id), quality=82, method=6)
            return id, "%.1f" % far(im), "own"
        return id, "NOTHING", "own"
    best, score, how = None, 0, "-"
    tries = [("as it is", {})]
    for n, kind, df, lo, hi, fac, lst in params.get(id, []):
        if kind in ("constant", "animated", "keyframe", "simplekeyframe", "double") :
            try: a, b, k = float(lo), float(hi), float(fac or 1) or 1
            except ValueError: continue
            for part in (.8, .25): tries.append(("%s %.2f" % (n, part), {n: "%g" % ((a + (b - a) * part) / k)}))
        elif kind == "color": tries += [(n, {n: c}) for c in ("0xf39080ff", "#f39080")]
        elif kind == "bool": tries.append((n, {n: "0" if df == "1" else "1"}))
        elif kind == "list": tries += [("%s %s" % (n, v), {n: v}) for v in lst.split(";")[1:3]]
    for what, change in tries[:14]:
        im = run([[k, change.get(k, v)] for k, v in fx[id]] + [[k, v] for k, v in change.items() if k not in dict(fx[id])], id)
        if im is None or dull(im): continue
        s = far(im)
        if s > score: best, score, how = im, s, what
        if s > 6: break
    if best is not None and score > 1.2: best.resize((320, 180), Image.LANCZOS).save("%s/%s.webp" % (OUT, id.replace("/", "_")), quality=82, method=6); return id, "%.1f" % score, how
    return id, "NOTHING", how
base.resize((320, 180), Image.LANCZOS).save(OUT + "/_source.webp", quality=86, method=6)
want = sys.argv[4:] or sorted(fx)
with cf.ThreadPoolExecutor(10) as ex:
    for r in ex.map(one, want): print(*r, sep="\t", flush=True)
