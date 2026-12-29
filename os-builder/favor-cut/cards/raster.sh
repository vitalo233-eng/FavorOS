#!/bin/bash
# In the build container: SVG pictures become one lossless film and two stills.
cd "$1"
export QT_QPA_PLATFORM=offscreen LC_ALL=C.UTF-8
M=/opt/favor-cut/bin/melt
$M "$PWD/.all.svg" ttl=1 out=39 -profile atsc_720p_25 -consumer avformat:frames.mkv s=640x360 vcodec=ffv1 an=1 progressive=1 r=25 >/dev/null 2>&1
ls -la frames.mkv
