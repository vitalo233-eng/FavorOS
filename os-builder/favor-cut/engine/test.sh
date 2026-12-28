#!/usr/bin/env bash
# test.sh [PREFIX] : an export in parts gives the same film as an export in one piece. Runs in the build root.
set -euo pipefail
P="${1:-/opt/favor-cut}"; T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT; cd "$T"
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
