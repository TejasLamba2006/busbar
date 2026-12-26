#!/usr/bin/env python3
"""Runs a built busbar-app on a real desktop: python3 smoke.py <binary> <screenshot-dir>

Opens a local page twice and checks what the page reports back: it ran, a popup stayed out of the
app, and the login cookie and localStorage survived the restart. Use a throwaway user account or
HOME: the app's real data directory is used.
"""
import http.server
import pathlib
import subprocess
import sys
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


def run(binary: str, url: str, shots: pathlib.Path, name: str) -> list[str]:
    reports.clear()
    app = subprocess.Popen([binary, url])
    deadline = time.monotonic() + 90
    while "done" not in reports and app.poll() is None and time.monotonic() < deadline:
        time.sleep(0.2)
    # Engines write cookies and storage to disk a moment later.
    time.sleep(8)
    try:
        from PIL import ImageGrab

        ImageGrab.grab().save(shots / f"{name}.png")
    except Exception as error:  # a runner may forbid screen capture
        print(f"no screenshot: {error}")
    alive = app.poll() is None
    if sys.platform == "win32":
        # Without /F this asks the window to close, like its close button.
        subprocess.run(["taskkill", "/PID", str(app.pid)], check=False)
        code = app.wait(30)
        assert code == 0, f"exit code {code} after closing the window"
    else:
        app.terminate()
        app.wait(30)
    seen = list(reports)
    print(name, seen)
    assert alive, "the app ended by itself"
    assert "done" in seen, "the page never ran"
    return seen


def main() -> None:
    binary, shots = sys.argv[1], pathlib.Path(sys.argv[2])
    shots.mkdir(parents=True, exist_ok=True)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}/"
    first = run(binary, url, shots, "first")
    assert "popup=null" in first, "a popup opened inside the app"
    second = run(binary, url, shots, "second")
    assert "cookie=session=abc" in second, "the login cookie was lost"
    assert "storage=kept" in second, "localStorage was lost"
    print("ok")


main()
