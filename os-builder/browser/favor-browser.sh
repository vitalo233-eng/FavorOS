#!/bin/sh
# Favor Browser. The sandbox uses user namespaces, no setuid helper is needed.
# GTK takes the theme and the "Animations" setting from the portal.
export CHROME_WRAPPER=/usr/bin/favor-browser CHROME_DESKTOP=favor-browser.desktop
export GTK_USE_PORTAL=1
exec /opt/favor-browser/favor-browser "$@"
