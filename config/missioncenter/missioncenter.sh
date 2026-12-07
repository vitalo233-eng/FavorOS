#!/bin/sh
# Mission Center («Диспетчер задач») in WiLi style; theme/accent/language from wili.toml.
. /usr/lib/wili/gtk-theme.sh
XDGD="$ROOT/system/missioncenter-xdg"
KFILE="$XDGD/glib-2.0/settings/keyfile"
if [ ! -f "$KFILE" ]; then
    mkdir -p "$XDGD/glib-2.0/settings"
    printf "[io/missioncenter/MissionCenter]\nwindow-width=1100\nwindow-height=720\nfirst-time-running=false\nperformance-smooth-graphs=true\n\n" > "$KFILE"
fi
wili_gtk_theme "$XDGD"
STYLE=dark; [ "$DARK" = false ] && STYLE=light
sed -i "/^window-interface-style=/d; s/^\[io\/missioncenter\/MissionCenter\]$/[io\/missioncenter\/MissionCenter]\nwindow-interface-style='$STYLE'/" "$KFILE"
exec /opt/winos/missioncenter/AppRun "$@"
