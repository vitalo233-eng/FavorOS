#!/usr/bin/env bash
# smooth.sh OUT : the card of Smooth Cut, ten pictures of a portrait that opens its eyes. Runs in the build root.
set -eu
P=/opt/favor-cut; HERE="$(cd "$(dirname "$0")" && pwd)"; OUT="$(realpath "$1")"; T="$(mktemp -d)"; cd "$T"
export LD_LIBRARY_PATH=$P/lib QT_QPA_PLATFORM=offscreen LC_ALL=C.UTF-8 FAVOR_CUT_EXPORT=1
python3 "$HERE/face.py" a.png 0; python3 "$HERE/face.py" b.png 1 60 -10
cat > s.mlt <<X
<mlt><profile width="1280" height="720" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/>
<producer id="a" in="0" out="9"><property name="resource">$T/a.png</property></producer><producer id="b" in="0" out="9"><property name="resource">$T/b.png</property></producer>
<playlist id="x"><entry producer="a" in="0" out="9"/></playlist><playlist id="y"><entry producer="b" in="0" out="9"/></playlist>
<tractor in="0" out="9"><track producer="x"/><track producer="y"/><transition in="0" out="9"><property name="mlt_service">favor_smooth</property><property name="a_track">0</property><property name="b_track">1</property></transition></tractor></mlt>
X
$P/bin/melt s.mlt -consumer avformat:s.mkv vcodec=ffv1 an=1 > /dev/null 2>&1
ffmpeg -v error -y -i s.mkv -vf "scale=160:90:flags=lanczos,tile=10x1" -frames:v 1 -q:v 3 "$OUT/way_favor_smooth.jpg"
rm -rf "$T"
