#!/bin/sh
# «Проводник» = GNOME Files (Nautilus) in WiLi style. `wili-files [path]` opens a window
# (the dock, desktop icons and menus call this name).
. /usr/lib/wili/gtk-theme.sh
XDGD="${HOME:-/root}/.config/wili-files"
KFILE="$XDGD/glib-2.0/settings/keyfile"
if [ ! -f "$KFILE" ]; then
    mkdir -p "$XDGD/glib-2.0/settings"
    printf "[org/gnome/nautilus/preferences]\ndefault-folder-viewer='icon-view'\nshow-delete-permanently=true\nshow-create-link=true\n\n[org/gnome/nautilus/window-state]\ninitial-size=(1100, 720)\n\n[org/gtk/gtk4/settings/file-chooser]\nsort-directories-first=true\n\n" > "$KFILE"
fi
wili_gtk_theme "$XDGD"
# The user dirs and bookmarks live in the real config dir.
[ -f "$HOME/.config/user-dirs.dirs" ] && ln -sf "$HOME/.config/user-dirs.dirs" "$XDGD/user-dirs.dirs"
mkdir -p "$XDGD/gtk-3.0"
[ -f "$XDGD/gtk-3.0/bookmarks" ] || printf "file:///var/lib/winos/drive_c Локальный диск (C:)\n" > "$XDGD/gtk-3.0/bookmarks"
# Like Windows: AppData stays hidden in the home folder.
[ -f "$HOME/.hidden" ] || printf "AppData\n" > "$HOME/.hidden"
export LD_PRELOAD=/usr/lib/wili/nonroot-shim.so
export GSETTINGS_SCHEMA_DIR=/usr/share/glib-2.0/schemas
if [ $# -eq 0 ]; then exec nautilus --new-window "$HOME"; fi
exec nautilus --new-window "$@"
