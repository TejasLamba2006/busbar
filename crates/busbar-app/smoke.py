#!/usr/bin/env python3
"""Drive the desktop window against a local server: `smoke.py <busbar-app> <screenshot dir>`.

Every run gets a throwaway home. On Linux it also types into the connect page, so it needs an X
display of its own (xvfb-run) and takes over its keyboard.
"""
import ctypes
import http.server
import json
import os
import pathlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

PAGE = b"""<!doctype html><title>smoke</title><body style="background:#142;color:#fff;font:28px sans-serif">
<pre id=o></pre><script>
const say = (t) => { document.getElementById('o').textContent += t + '\\n'; return fetch('/log?' + encodeURIComponent(t)) }
(async () => {
  await say('cookie=' + (document.cookie || 'none'))
  await say('storage=' + localStorage.getItem('k'))
  document.cookie = 'session=abc; max-age=99999; path=/'
  localStorage.setItem('k', 'kept')
  await say('popup=' + window.open('/popup', '_blank', 'width=600,height=700'))
  await say('done')
})()
</script>"""
reports: list[str] = []

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        url = urllib.parse.urlsplit(self.path)
        if url.path == "/log":
            reports.append(urllib.parse.unquote(url.query))
        self.send_response(200)
        self.send_header("content-type", "text/html")
        self.end_headers()
        self.wfile.write(PAGE if url.path == "/" else b"ok")

    def log_message(self, *_):
        pass

PASSWORD = "s3cret"
requests: list[str] = []

class Busbar(http.server.BaseHTTPRequestHandler):
    """The parts of a hosted Busbar the window talks to."""

    def reply(self, status: int, body: str, kind: str = "text/html", cookie: str = ""):
        self.send_response(status)
        self.send_header("content-type", kind)
        if cookie:
            self.send_header("set-cookie", cookie)
        self.end_headers()
        self.wfile.write(body.encode())

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        requests.append(path)
        signed_in = "session=1" in self.headers.get("cookie", "")
        if path == "/":
            self.send_response(302)
            self.send_header("location", "/dashboard" if signed_in else "/login")
            self.end_headers()
        elif path == "/api/auth/status":
            self.reply(200, json.dumps({"requireLogin": True, "authenticated": signed_in}), "application/json")
        else:
            title = {"/dashboard": "Fake dashboard", "/login": "Fake login page"}.get(path, "Fake Busbar")
            self.reply(200, f"<!doctype html><title>{title}</title><h1>{title}</h1>")

    def do_POST(self):
        password = json.loads(self.rfile.read(int(self.headers["content-length"])))["password"]
        requests.append(f"login {password}")
        if password == PASSWORD:
            self.reply(200, "{}", "application/json", "session=1; Max-Age=99999; Path=/; HttpOnly")
        elif password == "needs-code":
            body = '{"error":"Invalid authenticator code.","totpRequired":true}'
            self.reply(401, body, "application/json")
        else:
            self.reply(401, '{"error":"Wrong password, says the server."}', "application/json")

    def log_message(self, *_):
        pass

def serve(handler) -> tuple[http.server.ThreadingHTTPServer, str]:
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_port}"

def wait_for(predicate, app, timeout=90):
    deadline = time.monotonic() + timeout
    while not predicate() and app.poll() is None and time.monotonic() < deadline:
        time.sleep(0.2)
    assert predicate(), "the app did not reach the expected state"

def screenshot(shots: pathlib.Path, name: str):
    try:
        from PIL import ImageGrab

        ImageGrab.grab().save(shots / f"{name}.png")
    except Exception as error:  # a runner may forbid screen capture
        print(f"no screenshot: {error}")

def ask_to_close(app):
    # Without /F this asks the window to close, like its close button.
    subprocess.run(["taskkill", "/PID", str(app.pid)], check=False)


def windows_tray(binary: str, url: str, shots: pathlib.Path, settings: pathlib.Path) -> None:
    """Closing keeps the app in the tray until the setting says quit."""
    reports.clear()
    app = subprocess.Popen([binary, url])
    try:
        wait_for(lambda: "done" in reports, app)
        ask_to_close(app)
        time.sleep(5)
        screenshot(shots, "tray")
        assert app.poll() is None, "closing the window ended the app instead of keeping it in the tray"
        assert json.loads(settings.read_text())["noticeShown"], "the first close did not say that Busbar keeps running"
    finally:
        app.kill()
        app.wait(30)
    settings.write_text(json.dumps({"closeAction": "Quit"}))


def close_window(app):
    if sys.platform == "win32":
        ask_to_close(app)
    else:
        app.terminate()
    code = app.wait(30)
    # macOS has no handler for the signal, so it ends the app directly.
    return 0 if sys.platform == "darwin" and code == -signal.SIGTERM else code

def run(binary: str, url: str, shots: pathlib.Path, name: str) -> list[str]:
    reports.clear()
    app = subprocess.Popen([binary, url])
    wait_for(lambda: "done" in reports, app)
    # Engines write cookies and storage to disk a moment later.
    time.sleep(8)
    screenshot(shots, name)
    alive = app.poll() is None
    code = close_window(app)
    assert code == 0, f"exit code {code} after closing the window"
    seen = list(reports)
    print(name, seen)
    assert alive, "the app ended by itself"
    assert "done" in seen, "the page never ran"
    return seen

class XWindowAttributes(ctypes.Structure):
    _fields_ = [
        *[(name, ctypes.c_int) for name in ("x", "y", "width", "height", "border", "depth")],
        ("visual", ctypes.c_void_p), ("root", ctypes.c_ulong),
        *[(name, ctypes.c_int) for name in ("kind", "bit_gravity", "win_gravity", "backing_store")],
        ("backing_planes", ctypes.c_ulong), ("backing_pixel", ctypes.c_ulong), ("save_under", ctypes.c_int),
        ("colormap", ctypes.c_ulong), ("map_installed", ctypes.c_int), ("map_state", ctypes.c_int),
        ("rest", ctypes.c_byte * 64),
    ]

class XClientMessage(ctypes.Structure):
    _fields_ = [
        ("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
        ("format", ctypes.c_int), ("data", ctypes.c_long * 5), ("pad", ctypes.c_long * 12),
    ]

class X:
    """Keys, clicks and the close button, with or without a window manager."""

    def __init__(self):
        self.x = ctypes.CDLL("libX11.so.6")
        self.test = ctypes.CDLL("libXtst.so.6")
        pointer, window = ctypes.c_void_p, ctypes.c_ulong
        self.x.XOpenDisplay.restype = pointer
        self.x.XDefaultRootWindow.restype = window
        self.x.XDefaultRootWindow.argtypes = [pointer]
        self.x.XInternAtom.restype = ctypes.c_ulong
        self.x.XInternAtom.argtypes = [pointer, ctypes.c_char_p, ctypes.c_int]
        self.x.XQueryTree.argtypes = [pointer, window, pointer, pointer, pointer, pointer]
        self.x.XFetchName.argtypes = [pointer, window, pointer]
        self.x.XFree.argtypes = [pointer]
        self.x.XGetWindowAttributes.argtypes = [pointer, window, pointer]
        self.x.XSendEvent.argtypes = [pointer, window, ctypes.c_int, ctypes.c_long, pointer]
        self.x.XKeysymToKeycode.argtypes = [pointer, ctypes.c_ulong]
        self.x.XKeycodeToKeysym.argtypes = [pointer, ctypes.c_ubyte, ctypes.c_int]
        self.x.XKeycodeToKeysym.restype = ctypes.c_ulong
        self.x.XFlush.argtypes = [pointer]
        self.x.XkbLockModifiers.argtypes = [pointer, ctypes.c_uint, ctypes.c_uint, ctypes.c_uint]
        self.x.XSetInputFocus.argtypes = [pointer, window, ctypes.c_int, ctypes.c_ulong]
        self.test.XTestFakeKeyEvent.argtypes = [pointer, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.test.XTestFakeMotionEvent.argtypes = [pointer, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
        self.test.XTestFakeButtonEvent.argtypes = [pointer, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.display = self.x.XOpenDisplay(None)
        assert self.display, "no X display"
        self.root = self.x.XDefaultRootWindow(self.display)

    def windows(self, title: str) -> list[int]:
        """The visible top-level windows with this title."""
        root, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
        children = ctypes.POINTER(ctypes.c_ulong)()
        self.x.XQueryTree(self.display, self.root, ctypes.byref(root), ctypes.byref(parent), ctypes.byref(children), ctypes.byref(count))
        found = []
        for window in children[: count.value]:
            name, attributes = ctypes.c_char_p(), XWindowAttributes()
            if not self.x.XGetWindowAttributes(self.display, window, ctypes.byref(attributes)) or attributes.map_state != 2:
                continue
            if self.x.XFetchName(self.display, window, ctypes.byref(name)):
                if name.value == title.encode():
                    found.append(window)
                self.x.XFree(name)
        if count.value:
            self.x.XFree(children)
        return found

    def close(self, window: int):
        event = XClientMessage(type=33, window=window, format=32)
        event.message_type = self.x.XInternAtom(self.display, b"WM_PROTOCOLS", 0)
        event.data[0] = self.x.XInternAtom(self.display, b"WM_DELETE_WINDOW", 0)
        self.x.XSendEvent(self.display, window, 0, 0, ctypes.byref(event))
        self.x.XFlush(self.display)

    def focus(self, window: int):
        """Keyboard input to this window; without a window manager nothing else gives it."""
        self.x.XSetInputFocus(self.display, window, 2, 0)
        self.click(5, 5)

    def key(self, keysym: int, modifiers: int = 0):
        code = self.x.XKeysymToKeycode(self.display, keysym)
        if self.x.XKeycodeToKeysym(self.display, code, 0) != keysym and 0x20 < keysym < 0x7F:
            modifiers |= SHIFT
        # Set as state: Xwayland does not turn a faked Shift or Control press into one.
        self.x.XkbLockModifiers(self.display, CORE_KEYBOARD, SHIFT | CONTROL, modifiers)
        self.test.XTestFakeKeyEvent(self.display, code, 1, 0)
        self.test.XTestFakeKeyEvent(self.display, code, 0, 0)
        self.x.XkbLockModifiers(self.display, CORE_KEYBOARD, SHIFT | CONTROL, 0)
        self.x.XFlush(self.display)
        time.sleep(0.05)

    def type(self, text: str):
        for char in text:
            self.key(ord(char))

    def click(self, x: int, y: int):
        self.test.XTestFakeMotionEvent(self.display, -1, x, y, 0)
        self.test.XTestFakeButtonEvent(self.display, 1, 1, 0)
        self.test.XTestFakeButtonEvent(self.display, 1, 0, 0)
        self.x.XFlush(self.display)
        time.sleep(0.3)

TAB, ENTER = 0xFF09, 0xFF0D
SHIFT, CONTROL, CORE_KEYBOARD = 1, 4, 0x100

def gdbus(dest: str, path: str, method: str, *args: str) -> str:
    command = ["gdbus", "call", "--session", "--timeout", "5", "--dest", dest, "--object-path", path, "--method", method, *args]
    return subprocess.run(command, capture_output=True, text=True, check=False).stdout

class Window:
    """One run of the app, with what it printed."""

    def __init__(self, x: X, binary: str, *args: str):
        self.x = x
        self.log = tempfile.TemporaryFile("w+")
        self.app = subprocess.Popen([binary, *args], stderr=self.log)

    def shown(self) -> int:
        wait_for(lambda: bool(self.x.windows("Busbar")), self.app, 30)
        return self.x.windows("Busbar")[0]

    def requested(self, request: str):
        wait_for(lambda: request in requests, self.app, 30)

    def exited(self):
        code = self.app.wait(30)
        self.log.seek(0)
        output = self.log.read()
        assert code == 0, f"exit code {code}: {output}"
        assert "CRITICAL" not in output, output

    def quit(self):
        self.x.focus(self.shown())
        self.x.key(ord("q"), CONTROL)
        self.exited()

    def menu(self) -> dict[str, str]:
        """The tray menu as the tray host reads it: label to item id."""
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and self.app.poll() is None:
            bus = "org.freedesktop.DBus", "/org/freedesktop/DBus"
            for name in re.findall(r"'(:[\d.]+)'", gdbus(*bus, "org.freedesktop.DBus.ListNames")):
                owner = gdbus(*bus, "org.freedesktop.DBus.GetConnectionUnixProcessID", name)
                if f"uint32 {self.app.pid}," not in owner:
                    continue
                layout = gdbus(name, "/org/ayatana/NotificationItem/busbar/Menu", "com.canonical.dbusmenu.GetLayout", "--", "0", "-1", "[]")
                items = re.findall(r"\((?:int32 )?(\d+), \{[^}]*?'label': <'([^']*)'>", layout)
                if items:
                    self.bus_name = name
                    return {label: item for item, label in items}
            time.sleep(0.5)
        raise AssertionError("no tray menu")

    def choose(self, label: str):
        item = self.menu()[label]
        gdbus(self.bus_name, "/org/ayatana/NotificationItem/busbar/Menu", "com.canonical.dbusmenu.Event", item, "clicked", "<0>", "0")

def connect(x: X, window: Window, address: str | None, password: str):
    """Fills the connect page and submits it; `None` keeps the address already there."""
    main = window.shown()
    time.sleep(2)
    x.focus(main)
    x.key(TAB)
    if address:
        x.type(address)
    x.key(TAB)
    x.type(password)

def linux_flow(binary: str, shots: pathlib.Path):
    x = X()
    server, url = serve(Busbar)
    address = url.removeprefix("http://")

    first = Window(x, binary, "--remote")
    first.shown()
    time.sleep(2)
    screenshot(shots, "01-connect")
    connect(x, first, address, "wrong")
    screenshot(shots, "02-typed")
    requests.clear()
    x.key(ENTER)
    first.requested("login wrong")
    time.sleep(3)
    screenshot(shots, "03-wrong-password")
    # The server's root leads to /login once; a second visit would replace the connect page.
    assert requests.count("/login") == 1, "a wrong password left the connect page"
    # A second factor is asked for by the dashboard's own login page, not the connect page.
    connect(x, first, None, "needs-code")
    requests.clear()
    x.key(ENTER)
    wait_for(lambda: requests.count("/login") == 2, first.app, 30)
    time.sleep(2)
    screenshot(shots, "03b-second-factor")
    first.quit()
    shutil.rmtree(os.path.join(os.environ["XDG_DATA_HOME"], "busbar-app"))
    first = Window(x, binary, "--remote")
    connect(x, first, address, PASSWORD)
    x.key(ENTER)
    first.requested(f"login {PASSWORD}")
    first.requested("/dashboard")
    time.sleep(2)
    screenshot(shots, "04-dashboard")

    main = first.shown()
    x.close(main)
    time.sleep(2)
    assert first.app.poll() is None, "closing the window without a tray ended the app"
    screenshot(shots, "05-closed-without-tray")
    second = Window(x, binary, "--remote")
    second.exited()
    time.sleep(1)
    assert x.windows("Busbar") == [main], "starting again did not bring the same window back"
    first.quit()

    for start in range(20):
        requests.clear()
        again = Window(x, binary, "--remote")
        again.requested("/dashboard")
        if start == 0:
            time.sleep(2)
            screenshot(shots, "06-next-start")
            assert not any(request.startswith("login") for request in requests), "the session was lost"
        if start % 2:
            again.app.terminate()
            again.exited()
        else:
            again.quit()

    launcher = pathlib.Path(os.environ["XDG_DATA_HOME"], "applications", "busbar.desktop")
    assert " --app --remote\n" in launcher.read_text(), "no launcher for the dock to take the icon from"
    # Asking for a server shows the form although one is saved, in a new window and in a running one.
    requests.clear()
    asked = Window(x, binary, "--switch-server")
    asked.shown()
    time.sleep(3)
    screenshot(shots, "06b-switch-server")
    assert not requests, f"the saved server was opened instead of the form: {requests}"
    connect(x, asked, None, PASSWORD)
    x.key(ENTER)
    asked.requested("/dashboard")
    Window(x, binary, "--switch-server").exited()
    time.sleep(2)
    screenshot(shots, "06c-switch-server-running")
    requests.clear()
    connect(x, asked, None, PASSWORD)
    x.key(ENTER)
    asked.requested("/dashboard")
    asked.quit()

    server.shutdown()
    server.server_close()
    down = Window(x, binary, "--remote")
    down.shown()
    time.sleep(3)
    screenshot(shots, "07-server-down")
    server, url = serve(Busbar)
    requests.clear()
    # The page is the connect page again: another address can be entered.
    x.focus(down.shown())
    x.key(TAB)
    x.key(ord("a"), CONTROL)
    x.type(url.removeprefix("http://"))
    x.key(TAB)
    x.type(PASSWORD)
    x.key(ENTER)
    down.requested("/dashboard")
    down.quit()
    tray_flow(x, binary, url, shots)
    server.shutdown()

def tray_flow(x: X, binary: str, url: str, shots: pathlib.Path):
    """Stands in for a tray host: a name on the bus that answers, and the menu read back over it."""
    missing = [tool for tool in ("dbus-test-tool", "gdbus") if not shutil.which(tool)]
    for name in ("libayatana-appindicator3.so.1", "libappindicator3.so.1"):
        try:
            ctypes.CDLL(name)
            break
        except OSError:
            pass
    else:
        missing.append("libappindicator")
    if missing:
        print(f"tray not tested, missing: {', '.join(missing)}")
        return
    host = subprocess.Popen(["dbus-test-tool", "echo", "--name=org.kde.StatusNotifierWatcher"])
    try:
        time.sleep(1)
        requests.clear()
        remote = Window(x, binary, "--remote")
        remote.requested("/dashboard")
        labels = remote.menu()
        assert "Switch server" in labels and "Quit and stop the server" not in labels, labels

        main = remote.shown()
        x.close(main)
        time.sleep(2)
        screenshot(shots, "08-first-hide-notice")
        for dialog in x.windows("busbar") + x.windows(""):
            x.close(dialog)
        wait_for(lambda: not x.windows("Busbar"), remote.app, 10)
        assert remote.app.poll() is None, "closing to the tray ended the app"
        screenshot(shots, "09-hidden")
        Window(x, binary, "--remote").exited()
        assert remote.shown() == main, "starting again did not bring the same window back"

        x.close(main)
        wait_for(lambda: not x.windows("Busbar"), remote.app, 10)
        remote.choose("Open Busbar")
        remote.shown()
        remote.choose("Switch server")
        time.sleep(2)
        screenshot(shots, "10-switch-server")
        remote.choose("Quit")
        remote.exited()

        for form in (f"--app={url}", f"--local-url={url}"):
            requests.clear()
            local = Window(x, binary, form)
            local.shown()
            local.requested("/")
            labels = local.menu()
            assert "Quit and stop the server" in labels and "Switch server" not in labels, (form, labels)
            time.sleep(2)
            screenshot(shots, "11-local")
            local.choose("Quit")
            local.exited()
    finally:
        host.kill()

def main() -> None:
    binary, shots = os.path.abspath(sys.argv[1]), pathlib.Path(sys.argv[2])
    linux = sys.platform.startswith("linux")
    if linux and "BUSBAR_SMOKE" not in os.environ and shutil.which("dbus-run-session"):
        # A session bus of its own: no real keyring, tray or other Busbar is reachable.
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as home:
            env = dict(os.environ, BUSBAR_SMOKE="1", HOME=home, GDK_BACKEND="x11", NO_AT_BRIDGE="1")
            for name in ("XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"):
                env[name] = os.path.join(home, name)
                os.mkdir(env[name], 0o700)
            env.pop("WAYLAND_DISPLAY", None)
            env.pop("BROWSER", None)
            apps = pathlib.Path(env["XDG_DATA_HOME"], "applications")
            apps.mkdir()
            (apps / "smoke-browser.desktop").write_text(
                f"[Desktop Entry]\nType=Application\nName=smoke\nExec=sh -c 'echo \"$0\" >> {home}/opened' %u\n"
                "MimeType=x-scheme-handler/http;x-scheme-handler/https;\n"
            )
            pathlib.Path(env["XDG_CONFIG_HOME"], "mimeapps.list").write_text(
                "[Default Applications]\nx-scheme-handler/http=smoke-browser.desktop\n"
            )
            raise SystemExit(subprocess.run(["dbus-run-session", "--", sys.executable, __file__, binary, str(shots)], env=env).returncode)
    assert not linux or "BUSBAR_SMOKE" in os.environ, "dbus-run-session is needed for a throwaway session"
    shots.mkdir(parents=True, exist_ok=True)
    server, url = serve(Handler)
    url += "/"
    if sys.platform == "win32":
        os.environ["APPDATA"] = tempfile.mkdtemp()
        windows_tray(binary, url, shots, pathlib.Path(os.environ["APPDATA"], "Busbar", "settings.json"))
    first = run(binary, url, shots, "first")
    assert "popup=null" in first, "a popup opened inside the app"
    if linux:
        opened = pathlib.Path(os.environ["HOME"], "opened")
        assert opened.is_file() and "/popup" in opened.read_text(), "the popup did not go to the browser"
    second = run(binary, url, shots, "second")
    assert "cookie=session=abc" in second, "the login cookie was lost"
    assert "storage=kept" in second, "localStorage was lost"

    reports.clear()
    app = subprocess.Popen([binary, url])
    wait_for(lambda: "done" in reports, app)
    code = close_window(app)
    assert code == 0, f"exit code {code} after quitting the app"
    server.shutdown()
    if linux:
        # The remote flow starts with nothing saved.
        shutil.rmtree(os.path.join(os.environ["XDG_DATA_HOME"], "busbar-app"), ignore_errors=True)
        linux_flow(binary, shots)
    print("ok")

main()
