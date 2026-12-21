"""Check setup in disposable Chromium profiles against a loopback test server."""
from pathlib import Path
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from playwright.sync_api import sync_playwright
import tempfile, shutil, threading, json
ROOT = Path(__file__).resolve().parents[1]


class App(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/chrome-setup":
            data = (ROOT/"src/chrome-setup.html").read_bytes()
            mime = "text/html; charset=utf-8"
        elif self.path == "/api/status":
            data = json.dumps({"extension_dir": str(ext)}).encode()
            mime = "application/json"
        elif self.path == "/api/health" and self.server.online:
            data = b'{"app":"CloudBridge","version":"0.9.5","ok":true}'
            mime = "application/json"
        else:
            return self.send_error(503)
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp, \
        ThreadingHTTPServer(("127.0.0.1", 0), App) as server, sync_playwright() as pw:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    ext = Path(tmp)/"extension"
    shutil.copytree(ROOT/"extension", ext)
    for file in [ext/"background.js", ext/"content.js"]:
        file.write_text(file.read_text(encoding="utf8").replace("127.0.0.1:8787", f"127.0.0.1:{server.server_port}"), encoding="utf8")
    for enabled in (False, True):
        ctx = pw.chromium.launch_persistent_context(Path(tmp)/str(enabled), channel="chromium", headless=True,
              args=[f"--disable-extensions-except={ext}", f"--load-extension={ext}"] if enabled else [])
        page = ctx.new_page()
        for online in ([True,False,True] if enabled else [True]):
            server.online = online
            page.goto(f"http://127.0.0.1:{server.server_port}/chrome-setup")
            page.wait_for_function("document.querySelector('#connection').hasAttribute('data-ok')",timeout=9000)
            status = page.locator("#connection").inner_text()
            print(enabled, online, status, flush=True)
            assert page.locator("#guide").is_hidden() == (enabled and online)
            assert page.locator("#folder").text_content() == str(ext)
            if not enabled:
                assert "No extension response" in status
            elif not online:
                assert "unavailable" in status
            else:
                assert "is connected" in status
                assert "Automatic capture on" in page.locator("#detail").inner_text()
        ctx.close()
    server.shutdown()

