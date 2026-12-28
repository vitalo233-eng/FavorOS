#!/bin/sh
# vshot.sh NAME [scale]  -> $Q/NAME.png (+ NAME-s.png scaled)
Q=$(dirname "$0")
SSH="ssh -i $HOME/.ssh/favor_access -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR root@127.0.0.1"
$SSH "sh -c '/run/favor-ctl screenshot /run/v.png >/dev/null 2>&1; cat /run/v.png'" > "$Q/$1.png"
python3 -c "
from PIL import Image; im=Image.open('$Q/$1.png'); w,h=im.size; s=${2:-0.5}; im.resize((int(w*s),int(h*s))).save('$Q/$1-s.png')"
