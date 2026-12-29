#!/usr/bin/env bash
# test.sh [PREFIX] : an export in parts gives the same film as an export in one piece. Runs in the build root.
set -euo pipefail
P="${1:-/opt/favor-cut}"; HERE="$(cd "$(dirname "$0")" && pwd)"; T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT; cd "$T"
export LD_LIBRARY_PATH="$P/lib" QT_QPA_PLATFORM=offscreen FAVOR_CUT_HARDWARE=/dev/null LC_ALL=C.UTF-8
ffmpeg -v error -f lavfi -i testsrc2=s=640x360:r=25:d=24 -f lavfi -i sine=440:d=24 -c:v libx264 -preset ultrafast -c:a aac in.mp4
scene() { # NAME CONSUMER-ATTRIBUTES
    printf '<mlt><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/><consumer mlt_service="avformat" target="%s" in="0" out="599" real_time="-2" acodec="aac" %s/><producer id="p" in="0" out="599"><property name="mlt_service">avformat</property><property name="resource">%s/in.mp4</property></producer><playlist id="l"><entry producer="p" in="0" out="599"/></playlist></mlt>' "$T/$1" "$2" "$T" > "$1.mlt"
}
frames() { ffprobe -v error -select_streams v -count_packets -show_entries stream=nb_read_packets -of csv=p=0 "$1" | tr -d ,; }
fail() { echo "FAIL: $*" >&2; exit 1; }
for kind in 'mp4 vcodec="libx264" f="mp4" movflags="+faststart"' 'mkv vcodec="libx265" f="matroska"' 'mov vcodec="prores_ks" f="mov"'; do
    ext="${kind%% *}"; more="${kind#* }"
    scene "whole.$ext" "$more"; scene "parts.$ext" "$more"
    FAVOR_CUT_WHOLE=1 "$P/bin/favor-cut-parts" "$P/bin/melt" -progress2 "xml:$T/whole.$ext.mlt" 2>/dev/null
    "$P/bin/favor-cut-parts" "$P/bin/melt" -progress2 "xml:$T/parts.$ext.mlt" 2>log || fail "$ext: rc $?"
    grep -q "one piece" log && fail "$ext: fell back to one piece"
    [[ "$(frames "whole.$ext")" == 600 && "$(frames "parts.$ext")" == 600 ]] || fail "$ext: $(frames "whole.$ext") and $(frames "parts.$ext") frames"
    # The slightest shift of a piece would drop this far below.
    psnr="$(ffmpeg -hide_banner -i "whole.$ext" -i "parts.$ext" -lavfi '[0:v][1:v]psnr' -f null - 2>&1 | sed -n 's/.* min:\([0-9a-z.]*\).*/\1/p')"
    awk -v p="$psnr" 'BEGIN { exit !(p == "inf" || p > 32) }' || fail "$ext: the pictures differ, $psnr dB"
    ls -A | grep -q '\.parts$' && fail "$ext: the working folder stayed"
    echo "ok $ext: 600 frames, worst $psnr dB"
done

# A slowed clip cut from the middle: Smooth Motion draws between the frames shown there, not somewhere else in the film.
ffmpeg -v error -f lavfi -i testsrc2=s=640x360:r=25:d=10 -vf "negate=enable='gte(t,4)'" -c:v libx264 -preset ultrafast slow.mp4
for effect in "" '<filter><property name="mlt_service">favor_motion</property></filter>'; do
    name="slow${effect:+-drawn}"
    printf '<mlt><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/><producer id="p" in="0" out="999"><property name="mlt_service">timewarp</property><property name="resource">0.25:%s/slow.mp4</property><property name="length">1000</property>%s</producer><playlist id="l"><entry producer="p" in="200" out="216"/></playlist></mlt>' "$T" "$effect" > "$name.mlt"
    FAVOR_CUT_EXPORT=1 "$P/bin/melt" "$name.mlt" -consumer "avformat:$name.mkv" vcodec=ffv1 an=1 > /dev/null 2>&1
done
distinct() { ffmpeg -v error -i "$1" -map 0:v -f framemd5 - | awk -F, '!/^#/ { print $NF }' | sort -u | wc -l; }
psnr="$(ffmpeg -hide_banner -i slow.mkv -i slow-drawn.mkv -lavfi '[0:v][1:v]psnr' -f null - 2>&1 | sed -n 's/.* min:\([0-9a-z.]*\).*/\1/p')"
if [[ "$psnr" == inf ]]; then
    echo "skipped: no graphics card for Smooth Motion"
else
    (( $(distinct slow.mkv) < 7 && $(distinct slow-drawn.mkv) > 14 )) || fail "slowed clip: $(distinct slow-drawn.mkv) different frames of 17"
    awk -v p="$psnr" 'BEGIN { exit !(p > 18) }' || fail "slowed clip: frames from another place, $psnr dB"
    echo "ok slowed clip: every frame new and in its place, worst $psnr dB"
fi

# Sound: tones come out as loud as the bands, the compressor, the gate and the limiter say.
loud() { ffmpeg -hide_banner -ss 1 -t 2 -i "$1" -af volumedetect -f null - 2>&1 | sed -n 's/.*max_volume: \([-0-9.]*\) dB/\1/p'; }
tone() { # HZ SOUND WANTED
    ffmpeg -v error -y -f lavfi -i "sine=$1:r=48000:d=4,volume=8dB" -ac 2 tone.wav
    "$P/bin/melt" tone.wav -attach favor_sound sound="$2" -consumer avformat:out.wav vn=1 acodec=pcm_f32le f=wav > /dev/null 2>&1
    local got; got="$(awk -v a="$(loud out.wav)" -v b="$(loud tone.wav)" 'BEGIN { printf "%.1f", a - b }')"
    awk -v g="$got" -v w="$3" 'BEGIN { d = g - w; exit !(d < 0.7 && d > -0.7) }' || fail "sound $1 Hz [$2]: $got dB, not $3"
}
tone 450 "b2:450.0|6.00|1.000|0" 6; tone 5000 "b2:450.0|6.00|1.000|0" 0; tone 50 "b0:100.0|0.00|0.710|1" -12.3; tone 12000 "b4:3000.0|-9.00|0.710|0" -9
tone 1000 "comp:-20.00 ratio:4.00" -4.6; tone 1000 "gate:-40.00" 0; tone 1000 "limit:-16.00" -2.9; tone 1000 "makeup:3.00" 3
echo "ok sound"

# A clear voice: noise alone goes away; at nothing the sound only comes 40 ms later.
ffmpeg -v error -y -f lavfi -i "anoisesrc=c=pink:r=48000:a=0.2:d=6:seed=7" -ac 2 -c:a pcm_f32le noise.wav
for amount in 100 0; do
    "$P/bin/melt" noise.wav -attach favor_voice amount=$amount -consumer avformat:voice.wav vn=1 acodec=pcm_f32le f=wav > /dev/null 2>&1
    v[amount]=$(ffmpeg -hide_banner -ss 3 -i voice.wav -af volumedetect -f null - 2>&1 | sed -n 's/.*mean_volume: \(.*\) dB/\1/p')
done
was=$(ffmpeg -hide_banner -ss 3 -i noise.wav -af volumedetect -f null - 2>&1 | sed -n 's/.*mean_volume: \(.*\) dB/\1/p')
awk -v a="${v[100]}" -v b="${v[0]}" -v w="$was" 'BEGIN { exit !(a < w - 20 && b - w < 0.3 && w - b < 0.3) }' || fail "voice: noise $was dB, cleaned ${v[100]}, left ${v[0]}"
echo "ok voice: noise $was dB to ${v[100]}"

# A table of colours from a file (.cube): red and blue change places; without the file the picture stays.
{ echo "LUT_3D_SIZE 2"; for b in 0 1; do for g in 0 1; do for r in 0 1; do echo "$b $g $r"; done; done; done; } > "swap it.cube"
ffmpeg -v error -y -f lavfi -i color=c=0xC06020:s=640x360:r=25:d=1 -c:v ffv1 plain.mkv
colour() { # GRADE
    "$P/bin/melt" plain.mkv out=0 -attach favor_grade grade="$1" -consumer avformat:one.png vcodec=png pix_fmt=rgb24 an=1 > /dev/null 2>&1
    ffmpeg -v error -i one.png -vf scale=1:1 -f rawvideo -pix_fmt rgb24 - | od -An -tu1
}
near() { awk -v a="$1" -v b="$2" 'BEGIN { split(a, x, " "); split(b, y, " "); for (i = 1; i <= 3; ++i) { d = x[i] - y[i]; if (d > 6 || d < -6) exit 1 } }'; }
got="$(colour "lut:$T/swap%20it.cube")"; near "$got" "32 96 192" || fail "table of colours: $got"
got="$(colour "lut:$T/none.cube")"; near "$got" "192 96 32" || fail "a lost table: $got"
echo "ok table of colours"

# A clip says how it lies on the tracks below, also from inside a track of the editor, which is a tractor of its own.
ffmpeg -v error -y -f lavfi -i color=c=0x4060C0:s=1920x1080:r=25:d=1 -c:v ffv1 low.mkv; ffmpeg -v error -y -f lavfi -i color=c=0xC08040:s=1920x1080:r=25:d=1 -c:v ffv1 high.mkv
lies() { # FILTER
    cat > lies.mlt <<X
<mlt><profile width="1920" height="1080" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/>
<producer id="a" in="0" out="24"><property name="resource">$T/low.mkv</property></producer><producer id="b" in="0" out="24"><property name="resource">$T/high.mkv</property></producer>
<playlist id="pa"><entry producer="a" in="0" out="24"/></playlist><playlist id="pa2"/><tractor id="ta" in="0" out="24"><track producer="pa"/><track producer="pa2"/></tractor>
<playlist id="pb"><entry producer="b" in="0" out="24">$1</entry></playlist><playlist id="pb2"/><tractor id="tb" in="0" out="24"><track producer="pb"/><track producer="pb2"/></tractor>
<tractor id="m" in="0" out="24"><track producer="ta"/><track producer="tb"/><transition><property name="mlt_service">qtblend</property><property name="a_track">0</property><property name="b_track">1</property><property name="always_active">1</property></transition></tractor></mlt>
X
    "$P/bin/melt" lies.mlt out=0 -consumer avformat:one.png vcodec=png pix_fmt=rgb24 an=1 > /dev/null 2>&1
    ffmpeg -v error -i one.png -vf scale=1:1 -f rawvideo -pix_fmt rgb24 - | od -An -tu1
}
got="$(lies "")"; near "$got" "192 128 64" || fail "a clip over another: $got"
got="$(lies '<filter><property name="mlt_service">qtblend_mode</property><property name="mode">14</property></filter>')"; near "$got" "208 176 208" || fail "a clip over another as light: $got"
echo "ok blend modes"

# Backwards every frame is the one seen forwards, and does not cost the whole way from the key frame.
if command -v gcc > /dev/null && [ -d "$P/include/mlt-7" ]; then
    gcc -O2 "$HERE/back.c" -o back -I"$P/include/mlt-7" -L"$P/lib" -lmlt-7 -lm || fail "back.c"
    ffmpeg -v error -y -f lavfi -i testsrc2=s=1920x1080:r=30:d=10 -c:v libx264 -g 250 -pix_fmt yuv420p long.mp4
    ./back long.mp4 30 > back.txt 2>/dev/null || fail "backwards: $(cat back.txt)"
    ./back long.mp4 25 > back2.txt 2>/dev/null || fail "backwards at another rate: $(cat back2.txt)"
    echo "ok backwards: $(tail -1 back.txt)"
fi

# A node in time: half of the way between its keys, counted in frames of the clip, also when its beginning is cut off.
if command -v c++ > /dev/null; then c++ -std=c++20 -O2 "$HERE/moving.cpp" -o moving && ./moving || fail "nodes in time or the tracker"; fi
ffmpeg -v error -f lavfi -i color=red:s=320x180:r=25:d=4 -c:v ffv1 -pix_fmt bgr0 red.mkv
printf '<mlt><profile width="320" height="180" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/><producer id="p" in="0" out="99"><property name="mlt_service">avformat</property><property name="resource">%s/red.mkv</property></producer><playlist id="l"><entry producer="p" in="30" out="70"><filter in="30" out="70"><property name="mlt_service">favor_grade</property><property name="grade">@40 sat:50 @60 sat:0</property></filter></entry></playlist></mlt>' "$T" > keys.mlt
"$P/bin/melt" keys.mlt -consumer avformat:keys.mkv vcodec=ffv1 an=1 real_time=-1 > /dev/null 2>&1
spread() { ffmpeg -v error -i keys.mkv -vf "select=eq(n\,$1),scale=1:1,format=rgb24" -frames:v 1 -f rawvideo - | od -An -tu1 | awk '{ print $1 - $2 }'; }
awk -v a="$(spread 5)" -v b="$(spread 20)" -v c="$(spread 35)" 'BEGIN { exit !(a > 200 && b > a * 0.4 && b < a * 0.6 && c < 8) }' || fail "keys: $(spread 5) $(spread 20) $(spread 35)"
echo "ok keys and following"

# A title on nothing over a black film: it comes at the beginning of its clip and goes at its end, also when both are cut off.
printf '<mlt><profile width="320" height="180" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/><producer id="b" in="0" out="99"><property name="mlt_service">color</property><property name="resource">black</property></producer><producer id="p" in="0" out="199"><property name="mlt_service">color</property><property name="resource">0x00000000</property></producer><playlist id="one"><entry producer="b" in="0" out="99"/></playlist><playlist id="two"><blank length="10"/><entry producer="p" in="60" out="139"><filter><property name="mlt_service">favor_title</property><property name="alone">1</property><property name="words">look:rise size:30 text:Hello</property></filter></entry></playlist><tractor><track producer="one"/><track producer="two"/><transition><property name="a_track">0</property><property name="b_track">1</property><property name="mlt_service">qtblend</property></transition></tractor></mlt>' > titles.mlt
QT_QPA_PLATFORM=offscreen "$P/bin/melt" titles.mlt -consumer avformat:titles.mkv vcodec=ffv1 an=1 real_time=-1 > /dev/null 2>&1
light() { ffmpeg -v error -i titles.mkv -vf "select=eq(n\,$1),format=gray" -frames:v 1 -f rawvideo - | od -An -v -tu1 | awk '{ for (i = 1; i <= NF; ++i) s += $i; n += NF } END { printf "%.1f", s / n }'; }
awk -v a="$(light 10)" -v b="$(light 50)" -v c="$(light 86)" -v d="$(light 95)" 'BEGIN { exit !(a < 0.5 && b > 8 && c > 1 && c < b * 0.8 && d < 0.5) }' || fail "titles: $(light 10) $(light 50) $(light 86) $(light 95)"
echo "ok titles"

# Smooth Cut: a bright square stands in another place in the second shot. Half-way it is one square between the two, not two pale ones.
for n in 1 2; do ffmpeg -v error -y -f lavfi -i "color=0x203040:s=640x360,noise=alls=12:allf=t" -vf "drawbox=x=$((200 + n * 40)):y=130:w=100:h=100:color=white:t=fill" -frames:v 1 sq$n.png; done
cat > smooth.mlt <<X
<mlt><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/>
<producer id="a" in="0" out="10"><property name="resource">$T/sq1.png</property></producer><producer id="b" in="0" out="10"><property name="resource">$T/sq2.png</property></producer>
<playlist id="x"><entry producer="a" in="0" out="10"/></playlist><playlist id="y"><entry producer="b" in="0" out="10"/></playlist>
<tractor in="0" out="10"><track producer="x"/><track producer="y"/><transition in="0" out="10"><property name="mlt_service">favor_smooth</property><property name="a_track">0</property><property name="b_track">1</property></transition></tractor></mlt>
X
FAVOR_CUT_EXPORT=1 "$P/bin/melt" smooth.mlt -consumer avformat:smooth.mkv vcodec=ffv1 an=1 > /dev/null 2>&1
# How bright it is in the middle of the way at the left edge of the first square, inside, and at the right edge of the second.
at() { ffmpeg -v error -i smooth.mkv -vf "select=eq(n\,5),crop=8:40:$1:160,scale=1:1:flags=area,format=gray" -frames:v 1 -f rawvideo - | od -An -tu1 | tr -d ' '; }
l=$(at 244) m=$(at 306) r=$(at 368)
if "$P/bin/favor-cut-hardware" 2>/dev/null | grep -qi 'gpu\|card\|graphics'; then
    (( l < 90 && m > 220 && r < 90 )) || fail "smooth cut: $l $m $r"
    echo "ok smooth cut: one square on its way, $l $m $r"
else
    (( m > 200 )) || fail "smooth cut without a card: $l $m $r"
    echo "ok smooth cut: melting without a card, $l $m $r"
fi

# Every way begins near the first picture and ends near the second.
for kind in 0 1 2 3 4 5 6 7 8 9 10 11; do
    cat > way.mlt <<X
<mlt><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/>
<producer id="a" in="0" out="24"><property name="mlt_service">color</property><property name="resource">#ff303030</property></producer><producer id="b" in="0" out="24"><property name="mlt_service">color</property><property name="resource">#ffa0a0a0</property></producer>
<playlist id="x"><entry producer="a" in="0" out="24"/></playlist><playlist id="y"><entry producer="b" in="0" out="24"/></playlist>
<tractor in="0" out="24"><track producer="x"/><track producer="y"/><transition in="0" out="24"><property name="mlt_service">favor_way</property><property name="a_track">0</property><property name="b_track">1</property><property name="kind">$kind</property></transition></tractor></mlt>
X
    FAVOR_CUT_EXPORT=1 "$P/bin/melt" way.mlt -consumer avformat:way.mkv vcodec=ffv1 an=1 real_time=-1 > /dev/null 2>&1
    v=($(ffmpeg -v error -i way.mkv -vf "select=eq(n\,0)+eq(n\,24),scale=1:1:flags=area,format=gray" -fps_mode passthrough -f rawvideo - | od -An -v -tu1))
    (( ${#v[@]} == 2 && v[0] > 25 && v[0] < 75 && v[1] > 135 && v[1] < 185 )) || fail "way $kind: ${v[*]}"
done
echo "ok twelve ways"

# People, faces and distances in a drawn portrait.
if python3 "$HERE/tools/face.py" "$T/face.png" 1 0 130 2>/dev/null; then
    look() { # EFFECT PROPS… : the last of six frames, as grey 16 x 9 numbers in $v; what is transparent is black
        local f="" x
        for x in "${@:2}"; do f+="<property name=\"${x%%=*}\">${x#*=}</property>"; done
        cat > look.mlt <<X
<mlt><profile width="640" height="360" progressive="1" sample_aspect_num="1" sample_aspect_den="1" display_aspect_num="16" display_aspect_den="9" frame_rate_num="25" frame_rate_den="1" colorspace="709"/>
<producer id="g" in="0" out="5"><property name="mlt_service">color</property><property name="resource">#ff000000</property></producer>
<producer id="a" in="0" out="5"><property name="resource">$T/face.png</property><filter><property name="mlt_service">$1</property>$f</filter></producer>
<playlist id="x"><entry producer="g" in="0" out="5"/></playlist><playlist id="y"><entry producer="a" in="0" out="5"/></playlist>
<tractor in="0" out="5"><track producer="x"/><track producer="y"/><transition><property name="mlt_service">qtblend</property><property name="a_track">0</property><property name="b_track">1</property><property name="always_active">1</property></transition></tractor></mlt>
X
        FAVOR_CUT_EXPORT=1 QT_QPA_PLATFORM=offscreen "$P/bin/melt" look.mlt -consumer avformat:look.mkv vcodec=ffv1 an=1 > /dev/null 2>&1
        v=($(ffmpeg -v error -i look.mkv -vf "select=eq(n\,5),scale=16:9:flags=area,format=gray" -frames:v 1 -f rawvideo - | od -An -v -tu1))
    }
    look favor_none; plain=("${v[@]}")
    look favor_light amount=100 black=0
    (( v[16 * 6 + 1] > plain[16 * 6 + 1] && v[16 * 6 + 8] >= plain[16 * 6 + 8] - 12 )) || fail "light: ${plain[16 * 6 + 1]} to ${v[16 * 6 + 1]}, face ${v[16 * 6 + 8]}"
    echo "ok light: ${plain[16 * 6 + 1]} to ${v[16 * 6 + 1]}, face ${plain[16 * 6 + 8]} to ${v[16 * 6 + 8]}"
    cp face.png face-kept.png
    ffmpeg -v error -y -i face-kept.png -vf hue=s=0 face.png
    look favor_colour
    c=($(ffmpeg -v error -i look.mkv -vf "select=eq(n\,5),scale=16:9:flags=area,format=rgb24" -frames:v 1 -f rawvideo - | od -An -v -tu1))
    cp face-kept.png face.png
    i=$(( (16 * 6 + 8) * 3 ))
    (( c[i] > c[i + 2] + 8 )) || fail "colour: the face is ${c[i]} ${c[i + 1]} ${c[i + 2]}"
    echo "ok colour: a grey face became ${c[i]} ${c[i + 1]} ${c[i + 2]}"
    look favor_person mode=0
    (( v[16 * 2 + 13] < 25 && v[16 * 6 + 8] > plain[16 * 6 + 8] - 25 )) || fail "person: background ${v[16 * 2 + 13]}, face ${v[16 * 6 + 8]}"
    echo "ok person: background ${plain[16 * 2 + 13]} to ${v[16 * 2 + 13]}, face ${plain[16 * 6 + 8]} to ${v[16 * 6 + 8]}"
    look favor_faces mode=2
    (( v[16 * 6 + 8] < 25 && v[16 * 2 + 13] > plain[16 * 2 + 13] - 25 )) || fail "faces: ${v[16 * 6 + 8]}, beside ${v[16 * 2 + 13]}"
    echo "ok faces: covered ${plain[16 * 6 + 8]} to ${v[16 * 6 + 8]}, beside it nothing"
    look favor_depth mode=2
    (( v[16 * 6 + 8] > v[16 * 2 + 1] + 60 )) || fail "depth: face ${v[16 * 6 + 8]}, wall ${v[16 * 2 + 1]}"
    echo "ok depth: face ${v[16 * 6 + 8]}, wall ${v[16 * 2 + 1]}"
    ffmpeg -v error -y -loop 1 -t 1 -i "$T/face.png" -c:v libx264 -pix_fmt yuv420p face.mp4
    where=$("$P/bin/favor-cut-people" face.mp4 0 20 10 1 25 1 | tail -1)
    awk '{ exit !($1 == 20 && $2 > 0.4 && $2 < 0.6 && $3 > 0.5 && $3 < 0.85) }' <<< "$where" || fail "the frame that follows a face: $where"
    echo "ok following a face: $where"
    look favor_skin amount=100
    (( v[16 * 2 + 13] > plain[16 * 2 + 13] - 6 && v[16 * 6 + 8] > plain[16 * 6 + 8] - 30 )) || fail "skin: ${v[16 * 6 + 8]}"
    echo "ok skin: ${plain[16 * 6 + 8]} to ${v[16 * 6 + 8]}"
fi
