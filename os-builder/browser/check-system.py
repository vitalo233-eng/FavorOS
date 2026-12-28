#!/usr/bin/env python3
"""Checks how Favor Browser follows the system: theme, accent, "Animations", tablet mode, notifications,
sites as programs. A short window on the desktop, an empty profile, a bus with an imitation of the portal.

  check-system.py <favor-browser binary>"""
import functools, http.server, json, os, pathlib, shutil, signal, subprocess, sys, tempfile, threading
import importlib.util

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("check", HERE / "check.py")
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)
APP, GTK, FAVOR = "org.freedesktop.appearance", "org.gnome.desktop.interface", "ua.pp.favoros.desktop"


def imitation(folder):
    """The settings portal and the notification service; orders come through a pipe."""
    import dbus, dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    orange, blue = [dbus.Struct([dbus.Double(x) for x in c], signature="ddd") for c in ((1, .4, 0), (0, .4, 1))]
    # As crates/favor-portal answers.
    now = {APP: {"color-scheme": dbus.UInt32(1), "accent-color": orange, "contrast": dbus.UInt32(0)},
           GTK: {"color-scheme": dbus.String("prefer-dark"), "gtk-theme": dbus.String("Adwaita-dark"), "enable-animations": dbus.Boolean(True),
                 "text-scaling-factor": dbus.Double(1), "font-name": dbus.String("Inter 10")},
           FAVOR: {"tablet-mode": dbus.Boolean(False)}}
    orders = {"light": [(APP, "color-scheme", dbus.UInt32(2)), (GTK, "color-scheme", "prefer-light"), (GTK, "gtk-theme", "Adwaita")],
              "blue": [(APP, "accent-color", blue)], "still": [(GTK, "enable-animations", dbus.Boolean(False))],
              "tablet": [(FAVOR, "tablet-mode", dbus.Boolean(True))]}
    S = "org.freedesktop.portal.Settings"

    class Portal(dbus.service.Object):
        def value(self, ns, key):
            if key not in now.get(ns, {}):
                raise dbus.exceptions.DBusException("no such setting", name="org.freedesktop.portal.Error.NotFound")
            return now[ns][key]

        @dbus.service.method(S, "ss", "v")
        def Read(self, ns, key):
            v = self.value(ns, key)  # a variant in a variant
            return dbus.Struct(v, signature="ddd", variant_level=2) if isinstance(v, dbus.Struct) else type(v)(v, variant_level=2)

        @dbus.service.method(S, "ss", "v")
        def ReadOne(self, ns, key):
            return self.value(ns, key)

        @dbus.service.method(S, "as", "a{sa{sv}}")
        def ReadAll(self, spaces):
            return now

        @dbus.service.signal(S, "ssv")
        def SettingChanged(self, ns, key, value):
            pass

        @dbus.service.method("org.freedesktop.portal.OpenURI", "sha{sv}", "o")
        def OpenDirectory(self, window, fd, options):
            fd = fd.take()
            (folder / "shown").write_text(os.readlink(f"/proc/self/fd/{fd}"))
            os.close(fd)
            return dbus.ObjectPath("/org/freedesktop/portal/desktop/request/1")

        @dbus.service.method("org.freedesktop.DBus.Properties", "ss", "v")
        def Get(self, interface, name):
            return dbus.UInt32(2)

        @dbus.service.method("org.freedesktop.DBus.Properties", "s", "a{sv}")
        def GetAll(self, interface):
            return {"version": dbus.UInt32(2)}

    N = "org.freedesktop.Notifications"

    class Notices(dbus.service.Object):
        last = 0

        @dbus.service.method(N, "susssasa{sv}i", "u")
        def Notify(self, app, old, icon, title, body, actions, hints, timeout):
            with open(folder / "notices", "a") as f:
                f.write(json.dumps([str(app), str(title), str(body), [str(a) for a in actions], str(hints.get("desktop-entry", ""))]) + "\n")
            self.last += 1
            if "file.bin" in body:  # its last button of its own: "Show in folder"
                GLib.timeout_add(500, self.ActionInvoked, dbus.UInt32(self.last), [a for a in actions[::2] if a.isdigit()][-1])
            return dbus.UInt32(self.last)

        @dbus.service.signal(N, "us")
        def ActionInvoked(self, n, action):
            pass

        @dbus.service.method(N, "", "as")
        def GetCapabilities(self):
            return ["actions", "body", "body-markup", "icon-static"]

        @dbus.service.method(N, "", "ssss")
        def GetServerInformation(self):
            return "check", "FavorOS", "1", "1.2"

        @dbus.service.method(N, "u", "")
        def CloseNotification(self, n):
            pass

    names = [dbus.service.BusName(n, bus) for n in ("org.freedesktop.portal.Desktop", N)]
    portal = Portal(bus, "/org/freedesktop/portal/desktop")
    notices = Notices(bus, "/org/freedesktop/Notifications")

    def order(fd, _):
        for word in os.read(fd, 4096).decode().split():
            for ns, key, value in orders[word]:
                now[ns][key] = value
                portal.SettingChanged(ns, key, value)
        return True
    GLib.io_add_watch(os.open(folder / "orders", os.O_RDWR | os.O_NONBLOCK), GLib.IO_IN, order)
    (folder / "ready").touch()
    GLib.MainLoop().run()
    del names, notices


def main():
    binary = os.path.abspath(sys.argv[1])
    home = pathlib.Path(tempfile.mkdtemp(prefix="favor-browser-system-"))
    www = home / "www"
    www.mkdir()
    (www / "index.html").write_text("""<!DOCTYPE html><title>Program</title><link rel=manifest href=/m.json>
<meta name=viewport content="width=device-width"><h1>Program</h1><a id=file href=/file.bin download>file</a>""")
    (www / "file.bin").write_bytes(b"x" * 1000)
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=orange:s=192x192", "-frames:v", "1", str(www / "i.png")], check=True)
    (www / "m.json").write_text(json.dumps({"name": "Check program", "short_name": "Check", "start_url": "/", "id": "/", "display": "standalone",
                                             "icons": [{"src": "/i.png", "sizes": "192x192", "type": "image/png"}]}))
    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=www)
    handler.func.log_message = lambda *a: None
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    site = f"http://127.0.0.1:{server.server_port}/"
    os.mkfifo(home / "orders")
    (home / "got").mkdir()
    (home / "profile/Default").mkdir(parents=True)
    # Not by the debugging port: its downloads know nothing of folders.
    (home / "profile/Default/Preferences").write_text(json.dumps({"download": {"default_directory": str(home / "got")}}))
    (home / "run").mkdir(mode=0o700)
    (home / "bus.conf").write_text(base.BUS)
    env = {k: v for k, v in os.environ.items() if k in ("PATH", "LANG", "LD_LIBRARY_PATH")}
    env.update(HOME=str(home), XDG_RUNTIME_DIR=str(home / "run"), GTK_USE_PORTAL="1", XDG_CURRENT_DESKTOP="FavorOS",
               CHROME_DESKTOP="favor-browser.desktop", CHROME_WRAPPER="/usr/bin/favor-browser",
               WAYLAND_DISPLAY=os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
    script = f'"{sys.executable}" "{__file__}" --imitation "{home}" & while [ ! -e "{home}/ready" ]; do sleep 0.1; done; "$@"; kill $!'
    log = open(home / "log", "w")
    browser = subprocess.Popen(["dbus-run-session", f"--config-file={home}/bus.conf", "--", "sh", "-c", script, "sh", binary,
                                "--remote-debugging-port=0", f"--user-data-dir={home}/profile", "--no-first-run", "--ozone-platform=wayland",
                                "--enable-logging=stderr", "--enable-devtools-pwa-handler", "--remote-allow-origins=*", site], env=env, stdout=log, stderr=log, start_new_session=True)
    failed = []

    def check(name, what):
        try:
            r = what()
            ok = r is not False
        except Exception as e:  # noqa: BLE001 - every failure is a line of the report
            ok, r = False, f"{type(e).__name__} {e}"
        print(("ok    " if ok else "FAIL  ") + name + ("" if r in (True, False, None) else f": {r}"), flush=True)
        ok or failed.append(name)

    def order(word):
        with open(home / "orders", "w") as f:
            f.write(word + "\n")

    def notice(words):
        return base.until(lambda: next((l.strip() for l in (home / "notices").read_text().splitlines() if words in l), None), 10)
    try:
        f = home / "profile/DevToolsActivePort"
        port = base.until(lambda: f.read_text().split() if f.exists() else None)
        ws = base.Socket(f"ws://127.0.0.1:{port[0]}{port[1]}")
        page = base.Page(ws, site)
        media = lambda q: page.js(f"matchMedia('({q})').matches")
        check("the dark theme of the system", lambda: base.until(lambda: media("prefers-color-scheme: dark"), 8))
        own = base.Page(ws, "chrome://new-tab-page")
        color = lambda: own.js("getComputedStyle(document.documentElement).getPropertyValue('--color-sys-primary').trim()")

        def accent():
            first = base.until(color, 8)
            order("blue")
            return first + " → " + base.until(lambda: color() if color() != first else None, 8)
        check("the accent follows the system", accent)
        order("light")
        check("the light theme at once", lambda: base.until(lambda: media("prefers-color-scheme: light"), 8))
        check("motion is on", lambda: media("prefers-reduced-motion: no-preference"))
        order("still")
        check('"Animations" off reaches sites', lambda: base.until(lambda: media("prefers-reduced-motion: reduce"), 8))
        page.front()
        top = lambda: page.js("outerHeight - innerHeight")

        def tablet():
            before = top()
            order("tablet")
            return f"{before} → {base.until(lambda: top() if top() > before else None, 8)} points of bars"
        check("the tablet mode makes the bars larger", tablet)
        ws.call("Browser.grantPermissions", origin=site.rstrip("/"), permissions=["notifications"])
        page.js("new Notification('From a site', {body: 'Hello'}); 1")
        check("a site notifies through the system", lambda: notice("From a site"))

        def download():
            window = ws.call("Browser.getWindowForTarget", page.sid)["windowId"]
            ws.call("Browser.setWindowBounds", windowId=window, bounds={"windowState": "minimized"})
            base.time.sleep(1)
            base.until(lambda: page.js("document.visibilityState") == "hidden", 8)
            base.time.sleep(1)  # and the keyboard leaves the window
            page.js("document.getElementById('file').click()")
            return notice("file.bin")
        check("a finished download tells about itself", download)
        check("its button shows the file in the folder",
              lambda: base.until(lambda: (home / "shown").exists() and (home / "shown").read_text().endswith("/got/file.bin"), 10))

        def program():
            ws.call("PWA.install", page.sid, manifestId=site, installUrlOrBundleUrl=site)
            folder = home / ".local/share/applications"
            entry = base.until(lambda: next((p for p in folder.glob("*.desktop") if "Check" in p.read_text()), None), 15)
            return " | ".join(l for l in entry.read_text().splitlines() if l.startswith(("Name=", "Exec=", "Icon=", "StartupWMClass=")))
        check("a site becomes a program", program)
        try:
            ws.call("Browser.close")
        except (EOFError, OSError):
            pass
        browser.wait(20)
    finally:
        if browser.poll() is None:
            os.killpg(browser.pid, signal.SIGTERM)
        server.shutdown()
        if failed:
            print("log and profile:", home)
        else:
            shutil.rmtree(home, ignore_errors=True)
    return bool(failed)


if __name__ == "__main__":
    sys.exit(imitation(pathlib.Path(sys.argv[2])) if sys.argv[1] == "--imitation" else main())
