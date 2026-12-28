#!/usr/bin/env python3
"""Checks a finished Favor Browser on an empty profile of its own.

  check.py <favor-browser binary> [--window] [--keep] [-- <arguments of the browser>…]

Without --window nothing appears on the screen. The person's own profiles, Firefox's included,
are never opened: HOME is a new empty folder. Needs ffmpeg for the sample videos."""
import base64, functools, hashlib, http.server, json, os, pathlib, shutil, signal, socket, struct
import sqlite3, subprocess, sys, tempfile, threading, time, urllib.request

PAGE = """<!DOCTYPE html><meta name=viewport content="width=device-width"><title>Check</title>
<h1>Check</h1><a id=file href="/file.bin" download>file</a>
<video id=v muted playsinline></video>"""


BUS = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd"><busconfig><type>session</type>
<listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth><policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"""


class Socket:
    """The little of WebSocket that the debugging port needs."""

    def __init__(self, url):
        host, path = url[5:].split("/", 1)
        self.s = socket.create_connection(host.split(":"), timeout=60)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall((f"GET /{path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += self.s.recv(1)
        want = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest())
        assert want in head, head
        self.id = 0

    def read(self, n):
        out = b""
        while len(out) < n:
            part = self.s.recv(n - len(out))
            if not part:
                raise EOFError("the browser closed the connection")
            out += part
        return out

    def message(self):
        data = b""
        while True:
            a, b = self.read(2)
            n = b & 127
            if n == 126:
                n = struct.unpack(">H", self.read(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self.read(8))[0]
            part = self.read(n)
            if a & 15 in (0, 1):
                data += part
                if a & 128:
                    return json.loads(data)

    def call(self, method, session=None, **params):
        self.id += 1
        msg = {"id": self.id, "method": method, "params": params}
        if session:
            msg["sessionId"] = session
        data, mask = json.dumps(msg).encode(), os.urandom(4)
        size = bytes([128 | len(data)]) if len(data) < 126 else b"\xfe" + struct.pack(">H", len(data))
        self.s.sendall(b"\x81" + size + mask + bytes(c ^ mask[i % 4] for i, c in enumerate(data)))
        while True:
            m = self.message()
            if m.get("id") == self.id:
                if "error" in m:
                    raise RuntimeError(f"{method}: {m['error']}")
                return m["result"]


class Page:
    def __init__(self, ws, url):
        self.ws = ws
        target = ws.call("Target.createTarget", url="about:blank")["targetId"]
        self.sid = ws.call("Target.attachToTarget", targetId=target, flatten=True)["sessionId"]
        self.go(url)

    def go(self, url):
        self.ws.call("Page.navigate", self.sid, url=url)
        until(lambda: self.js("document.readyState") == "complete" and self.js("location.href") != "about:blank")

    def front(self):
        self.ws.call("Page.bringToFront", self.sid)

    def js(self, code):
        r = self.ws.call("Runtime.evaluate", self.sid, expression=code, awaitPromise=True, returnByValue=True)
        if "exceptionDetails" in r:
            raise RuntimeError(r["exceptionDetails"].get("exception", {}).get("description", "error in the page"))
        return r["result"].get("value")


def until(what, seconds=30):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if r := what():
                return r
        except (RuntimeError, OSError):
            pass
        time.sleep(0.2)
    raise TimeoutError("no answer in time")


def video(path, codec, *more):
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=3",
                    "-f", "lavfi", "-i", "sine=frequency=440:duration=3", "-c:v", codec, *more, str(path)], check=True)


def old_firefox(home):
    """A profile of a Firefox that is not installed any more."""
    p = home / ".mozilla/firefox/x.default-release"
    p.mkdir(parents=True)
    (p.parent / "profiles.ini").write_text("[Profile0]\nName=default\nIsRelative=1\nPath=x.default-release\nDefault=1\n")
    (p / "compatibility.ini").write_text("[Compatibility]\nLastVersion=146.0_1/1\nLastAppDir=/opt/firefox/browser\n")
    db = sqlite3.connect(p / "places.sqlite")
    db.executescript("""
        CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, hidden INTEGER, typed INTEGER);
        CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER, visit_date INTEGER, visit_type INTEGER);
        CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER, parent INTEGER, position INTEGER,
            title TEXT, keyword_id INTEGER, dateAdded INTEGER, guid TEXT);
        CREATE TABLE moz_keywords (id INTEGER PRIMARY KEY, keyword TEXT);
        CREATE TABLE moz_anno_attributes (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE moz_items_annos (id INTEGER PRIMARY KEY, item_id INTEGER, anno_attribute_id INTEGER);
        INSERT INTO moz_places VALUES (1, 'https://firefox-mark.example/', 'Mark', 1, 0, 1);
        INSERT INTO moz_bookmarks VALUES (1, 2, NULL, 0, 0, '', NULL, 1, 'root________'), (2, 2, NULL, 1, 0, 'menu', NULL, 1, 'menu________'),
            (3, 2, NULL, 1, 1, 'toolbar', NULL, 1, 'toolbar_____'), (5, 2, NULL, 1, 3, 'unfiled', NULL, 1, 'unfiled_____'),
            (6, 2, NULL, 1, 4, 'mobile', NULL, 1, 'mobile______'), (7, 1, 1, 3, 0, 'Mark', NULL, 1700000000000000, 'aaaaaaaaaaaa');""")
    db.commit()
    db.close()


def moved_bookmarks(profile):
    """As favor-migrate leaves them for a browser that was never opened."""
    root = lambda i, name, inside=(): {"children": list(inside), "id": i, "name": name, "type": "folder"}
    mark = {"type": "url", "name": "Moved", "url": "https://moved-mark.example/"}
    (profile / "Default").mkdir(parents=True)
    (profile / "Default/Bookmarks").write_text(json.dumps({"version": 1, "roots": {
        "bookmark_bar": root("1", "Bookmarks bar", [{"type": "folder", "name": "From Windows", "children": [mark]}]),
        "other": root("2", "Other bookmarks"), "synced": root("3", "Mobile bookmarks")}}))


def main():
    binary, window = os.path.abspath(sys.argv[1]), "--window" in sys.argv
    home = pathlib.Path(tempfile.mkdtemp(prefix="favor-browser-check-"))
    www = home / "www"
    www.mkdir()
    (www / "index.html").write_text(PAGE)
    (www / "file.bin").write_bytes(os.urandom(3 << 20))
    video(www / "h264.mp4", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac")
    video(www / "vp9.webm", "libvpx-vp9", "-b:v", "1M", "-c:a", "libopus")
    ext = home / "ext"
    ext.mkdir()
    (ext / "manifest.json").write_text(json.dumps({
        "manifest_version": 3, "name": "Check", "version": "1",
        "content_scripts": [{"matches": ["http://127.0.0.1/*"], "js": ["c.js"]}]}))
    (ext / "c.js").write_text("document.documentElement.dataset.extension = 'yes'")
    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=www)
    handler.func.log_message = lambda *a: None
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    site = f"http://127.0.0.1:{server.server_port}/"

    old_firefox(home)
    moved_bookmarks(home / "profile")
    env = {k: v for k, v in os.environ.items() if k in ("PATH", "LANG", "LD_LIBRARY_PATH") or k.startswith(("LIBVA_", "NVD_"))}
    run = home / "run"
    run.mkdir(mode=0o700)
    env.update(HOME=str(home), XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"), XDG_RUNTIME_DIR=str(run))
    if window:
        env["WAYLAND_DISPLAY"] = os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"])
    # A session bus of its own that starts no services: nothing here talks to the desktop.
    (home / "bus.conf").write_text(BUS)
    cmd = ["dbus-run-session", f"--config-file={home}/bus.conf", "--", binary, "--remote-debugging-port=0", f"--user-data-dir={home}/profile",
           "--no-first-run", "--enable-logging=stderr", "--vmodule=*vaapi*=1,*video_decoder*=1",
           "--enable-unsafe-extension-debugging", "--remote-allow-origins=*"]
    cmd += ["--ozone-platform=wayland", "--class=favor-browser"] if window else ["--headless=new"]
    cmd += sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    log = open(home / "log", "w")
    browser = subprocess.Popen(cmd, env=env, stdout=log, stderr=log, start_new_session=True)
    failed = []

    def check(name, what):
        try:
            r = what()
            ok = r is not False
        except Exception as e:  # noqa: BLE001 - every failure is a line of the report
            ok, r = False, e
        print(("ok    " if ok else "FAIL  ") + name + ("" if r in (True, False, None) else f": {r}"), flush=True)
        ok or failed.append(name)

    try:
        port = until(lambda: (home / "profile/DevToolsActivePort").read_text().split() if (home / "profile/DevToolsActivePort").exists() else None)
        ws = Socket(f"ws://127.0.0.1:{port[0]}{port[1]}")
        version = ws.call("Browser.getVersion")
        print(version["product"], "|", version["userAgent"])
        page = Page(ws, site)

        check("a page opens", lambda: page.js("document.querySelector('h1').textContent") == "Check")

        def sandbox():
            p = Page(ws, "chrome://sandbox")
            text = p.js("document.body.innerText")
            assert "adequately sandboxed" in text and "not adequately" not in text.lower(), text
            return " ".join(l.strip() for l in text.splitlines() if "Seccomp" in l or "Namespace" in l or "Yama" in l)
        check("the sandbox works", sandbox)

        def play(name):
            page.front()  # a hidden page pauses a video without sound
            r = page.js(f"""new Promise((ok, no) => {{ const v = document.getElementById('v');
                v.onerror = () => no(new Error(v.error.message)); v.onended = () => {{
                const q = v.getVideoPlaybackQuality(), c = new OffscreenCanvas(64, 36).getContext('2d');
                c.drawImage(v, 0, 0, 64, 36);
                const d = c.getImageData(0, 0, 64, 36).data, seen = new Set();
                for (let i = 0; i < d.length; i += 4) seen.add((d[i] >> 5) * 64 + (d[i + 1] >> 5) * 8 + (d[i + 2] >> 5));
                // The sample is a picture of many colors: a black or plain one means broken frames.
                if (seen.size < 12) no(new Error('the picture is broken: ' + seen.size + ' colors'));
                ok(q.totalVideoFrames + ' frames, dropped ' + q.droppedVideoFrames) }};
                v.src = '{name}'; v.play().catch(no) }})""")
            return r
        check("H.264 and AAC play", lambda: play("h264.mp4"))
        check("VP9 and Opus play", lambda: play("vp9.webm"))
        check("MSE takes H.264", lambda: page.js("MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.64001f, mp4a.40.2\"')"))

        def download():
            (home / "got").mkdir()
            ws.call("Browser.setDownloadBehavior", behavior="allow", downloadPath=str(home / "got"))
            page.js("document.getElementById('file').click()")
            until(lambda: (home / "got/file.bin").exists() and (home / "got/file.bin").stat().st_size == 3 << 20)
            return (home / "got/file.bin").read_bytes() == (www / "file.bin").read_bytes()
        check("a file downloads", download)

        def extension():
            ws.call("Extensions.loadUnpacked", path=str(ext))
            page.go(site + "?ext")
            return until(lambda: page.js("document.documentElement.dataset.extension")) == "yes"
        check("an extension works", extension)

        def marks():
            return json.dumps(Page(ws, "chrome://bookmarks").js("new Promise(r => chrome.bookmarks.getTree(r))"))
        check("bookmarks moved from another system are there", lambda: "moved-mark" in marks())

        def firefox():
            p = Page(ws, "chrome://settings/importData")
            assert "firefox-mark" not in marks(), "imported without being asked"
            name = p.js("""(async () => { const m = await import('chrome://settings/lazy_load.js');
                const b = m.ImportDataBrowserProxyImpl.getInstance(), all = await b.initializeImportDialog();
                const f = all.find(x => x.name.includes('Firefox'));
                if (!f) throw new Error(JSON.stringify(all));
                b.importData(f.index, {import_dialog_autofill_form_data: false, import_dialog_bookmarks: true,
                    import_dialog_history: false, import_dialog_saved_passwords: false, import_dialog_search_engine: false});
                return f.name })()""")
            until(lambda: "firefox-mark" in marks())
            return name
        check("bookmarks come from Firefox when asked", firefox)

        def gpu():
            p = Page(ws, "chrome://gpu")
            t = until(lambda: (lambda x: x if "Video Decode" in x else None)(p.js("(function f(n){let s='';for(const c of n.childNodes){s+=c.nodeType==3?c.data:f(c);if(c.shadowRoot)s+=f(c.shadowRoot)}return s})(document.body)")))
            words = ("Video Decode:", "Compositing:", "Rasterization:", "GL_RENDERER", "Decode h264", "Decode vp9", "Decode av1", "Decode hevc")
            return "; ".join(dict.fromkeys(l.strip(" *\t")[:110] for l in t.replace("*", "\n").splitlines() if any(w in l for w in words)))
        check("the graphics process answers", gpu)
        try:
            ws.call("Browser.close")
        except (EOFError, OSError):
            pass
        browser.wait(20)
        check("it closes by itself", lambda: browser.returncode == 0)
    finally:
        if browser.poll() is None:
            os.killpg(browser.pid, signal.SIGTERM)
        server.shutdown()
        if failed or "--keep" in sys.argv:
            print("log and profile:", home)
        else:
            shutil.rmtree(home, ignore_errors=True)
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
