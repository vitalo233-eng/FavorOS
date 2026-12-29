#!/usr/bin/env bash
# cards.sh OUT : pictures of the effects that show nothing with their ready values. Runs in the build root.
set -u
P=/opt/favor-cut; C="$(cd "$(dirname "$0")/../../src/src/favor/cards" && pwd)"; OUT="$(realpath "$1")"; T="$(mktemp -d)"; cd "$T"; mkdir -p "$OUT"
export LD_LIBRARY_PATH=$P/lib QT_QPA_PLATFORM=offscreen LC_ALL=C.UTF-8
ffmpeg -v error -y -i "$C/_source.jpg" -vf scale=640:360:flags=lanczos s.png
ffmpeg -v error -y -loop 1 -i s.png -f lavfi -i "anoisesrc=c=pink:a=0.9:r=48000:seed=5" -t 2 -r 25 -c:v ffv1 -c:a pcm_s16le s.mkv
one() { ffmpeg -v error -y -i "$1" -frames:v 1 -vf "scale=320:180:flags=lanczos" -q:v 3 "$OUT/$2.jpg"; }
f() { ffmpeg -v error -y -i s.png -filter_complex "$2" -frames:v 1 "o-$1.png" && one "o-$1.png" "$1"; } # ID FILTERS
m() { # ID SERVICE PROPERTIES… : over a dark ground, which shows what has become transparent
    local id=$1 s=$2 p=''; shift 2; for x in "$@"; do p+="<property name=\"${x%%=*}\">${x#*=}</property>"; done
    cat > "$id.mlt" <<X
<mlt><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/>
<producer id="g" in="0" out="49"><property name="mlt_service">color</property><property name="resource">#ff1b2130</property></producer>
<producer id="a" in="0" out="49"><property name="resource">$T/${FROM:-s.mkv}</property><filter><property name="mlt_service">$s</property>$p</filter></producer>
<playlist id="x"><entry producer="g" in="0" out="49"/></playlist><playlist id="y"><entry producer="a" in="0" out="49"/></playlist>
<tractor in="0" out="49"><track producer="x"/><track producer="y"/><transition><property name="mlt_service">qtblend</property><property name="a_track">0</property><property name="b_track">1</property><property name="always_active">1</property></transition><transition><property name="mlt_service">mix</property><property name="a_track">0</property><property name="b_track">1</property><property name="always_active">1</property><property name="sum">1</property></transition></tractor></mlt>
X
    # The whole way up to the picture: what listens has to have heard something.
    "$P/bin/melt" "$id.mlt" in=0 out=20 -consumer avformat:"m-$id.mkv" vcodec=ffv1 acodec=pcm_s16le real_time=-1 > "$id.log" 2>&1
    ffmpeg -v error -y -i "m-$id.mkv" -vf "select=gte(n\,20)" -frames:v 1 "m-$id.png"
    [ -s "m-$id.png" ] && one "m-$id.png" "$id" || echo "no $id"
}
# Transparency
ffmpeg -v error -y -f lavfi -i "gradients=s=640x360:c0=black:c1=white:x0=0:y0=0:x1=640:y1=360:nb_colors=2" -frames:v 1 g.png
ffmpeg -v error -y -f lavfi -i color=black:s=640x360 -vf "geq=lum='255*clip(1.25-hypot((X-250)/250,(Y-170)/190),0,1)':cb=128:cr=128" -frames:v 1 round.png
m shape shape resource="$T/round.png" mix=55 softness=0.2 use_luminance=1 use_mix=1 invert=1
cp "$OUT/shape.jpg" "$OUT/mask_start-shape.jpg" 2>/dev/null
R='{"0":[[[0.27,0.05],[0.27,0.05],[0.27,0.05]],[[0.52,0.3],[0.52,0.3],[0.52,0.3]],[[0.44,0.78],[0.44,0.78],[0.44,0.78]],[[0.22,0.78],[0.22,0.78],[0.22,0.78]],[[0.08,0.35],[0.08,0.35],[0.08,0.35]]]}'
m rotoscoping rotoscoping spline="$R" mode=alpha alpha_operation=clear feather=6 feather_passes=2
cp "$OUT/rotoscoping.jpg" "$OUT/mask_start-rotoscoping.jpg" 2>/dev/null
m frei0r.transparency frei0r.transparency 0=0.45
f avfilter.hsvkey "[0]format=rgba,hsvkey=hue=240:sat=0.5:val=0.55:similarity=0.2:blend=0.1[f];color=0x1b2130:s=640x360[c];[c][f]overlay=shortest=1"
m obscure obscure start="24%/8%:32%x66%:100"
m spot_remover spot_remover rect="51% 6% 13% 32% 1"
m pillar_echo pillar_echo rect="33% 0 34% 100%" blur=8
ffmpeg -v error -y -i s.png -vf "format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*lt(hypot((X-190)/76,(Y-128)/100),1)',scale=850:-1,crop=640:360:0:0" cut.png
FROM=cut.png m dropshadow dropshadow radius=9 x=9 y=9 color="#d0000000"
# Sound seen
m audiospectrum audiospectrum type=bar bgcolor=0x00000000 color.1=0x38bdf8ff color.2=0x34d399ff color.3=0xfbbf24ff thickness=9 rect="6% 15% 88% 75%" bands=26 threshold=-60 fill=1 mirror=0
m audiowaveform audiowaveform bgcolor=0x00000000 color.1=0xffffffff thickness=2 rect="0 25% 100% 50%" fill=0 show_channel=1
m audiolevelgraph audiolevelgraph type=segment bgcolor=0x00000000 color.1=0xf87171ff color.2=0xfbbf24ff color.3=0x34d399ff thickness=14 rect="28% 12% 44% 76%" channels=2 segments=16 segment_gap=5 gorient=vertical
m audiowave audiowave
m dance dance frequency_low=20 frequency_high=9000 threshold=-46 osc=5 initial_zoom=112 zoom=30 clockwise=14 left=6 window_size=2048
# Colour, sharpness, drawing
f avfilter.cas cas=1,cas=0.9
f avfilter.curves "curves=r='0/0 0.4/0.3 1/1':g='0/0.04 0.5/0.55 1/0.95':b='0/0.2 0.5/0.5 1/0.75'"
f frei0r.bezier_curves "curves=m='0/0 0.25/0.12 0.75/0.9 1/1'"
f avfilter.huesaturation "huesaturation=hue=60:saturation=0.4"
f avfilter.hqdn3d "split[a][b];[a]noise=alls=70:allf=t,crop=320:360:0:0[l];[b]hqdn3d=6,crop=320:360:320:0[r];[l][r]hstack"
f avfilter.drawbox "drawbox=x=120:y=30:w=170:h=270:color=0x38BDF8:t=8"
f avfilter.fillborders "crop=500:280,pad=640:360:70:40,fillborders=left=70:right=70:top=40:bottom=40:mode=mirror"
f frei0r.scanline0r "geq=lum='lum(X,Y)*(0.35+0.65*gt(mod(Y,6),2))':cb='cb(X,Y)':cr='cr(X,Y)'"
f frei0r.facebl0r "split[a][b];[b]crop=170:190:145:35,gblur=16[f];[a][f]overlay=145:35"
f avfilter.backgroundkey "format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*lt(hypot((X-190)/85,(Y-130)/110),1)'[f];color=0x1b2130:s=640x360[c];[c][f]overlay=shortest=1"
for k in hqx xbr; do f avfilter.$k "split[a][b];[a]scale=64:36:flags=area,scale=640:360:flags=neighbor,crop=320:360:0:0[l];[b]scale=64:36:flags=area,$k=4,scale=640:360,crop=320:360:320:0[r];[l][r]hstack"; done
f avfilter.epx "split[a][b];[a]scale=64:36:flags=area,scale=640:360:flags=neighbor,crop=320:360:0:0[l];[b]scale=64:36:flags=area,epx=3,scale=640:360:flags=neighbor,crop=320:360:320:0[r];[l][r]hstack"
# Neural: a small picture grown; a movement with the frames between
f favor_upscale "split[a][b];[a]scale=80:45:flags=area,scale=640:360:flags=bicubic,crop=320:360:0:0[l];[b]crop=320:360:320:0,unsharp=5:5:0.8[r];[l][r]hstack,drawbox=x=318:y=0:w=4:h=360:color=white:t=fill"
f favor_motion "split=5[a][b][c][d][e];[b]format=rgba,colorchannelmixer=aa=0.2,crop=150:250:112:12[w1];[c]format=rgba,colorchannelmixer=aa=0.35,crop=150:250:112:12[w2];[d]format=rgba,colorchannelmixer=aa=0.55,crop=150:250:112:12[w3];[e]crop=150:250:112:12[w4];[a][w1]overlay=230:12[x];[x][w2]overlay=300:12[y];[y][w3]overlay=370:12[z];[z][w4]overlay=112:12"
ls "$OUT" | wc -l
