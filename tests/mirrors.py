"""Run with python tests/mirrors.py [path-to-cloudbridge.exe]."""
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread
import hashlib
import subprocess
import sys
import tempfile
import time

exe = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/cloudbridge.exe").resolve()
data = bytes(range(251)) * 150000
digest = hashlib.sha256(data).hexdigest()


class Source(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_HEAD(self):
        self.respond(False)

    def do_GET(self):
        self.respond(True)

    def respond(self, body):
        requested = self.headers.get("Range")
        lo, hi = 0, len(data)-1
        if requested:
            a, b = requested.removeprefix("bytes=").split("-")
            lo, hi = int(a), int(b or hi)
        if self.path == "/offline":
            self.send_error(503)
            return
        if self.path == "/slow":
            time.sleep(.15)
        self.send_response(206 if requested else 200)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(hi-lo+1))
        if requested:
            self.send_header("Content-Range", f"bytes {lo}-{hi}/{len(data)}")
        self.end_headers()
        if body:
            self.server.sent += hi-lo+1
            chunk = data[lo:hi+1]
            if self.path == "/bad":
                chunk = bytes(len(chunk))
            try:
                self.wfile.write(chunk)
            except (ConnectionError, OSError):
                pass


with ExitStack() as stack:
    tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    servers = []
    for _ in range(2):
        server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Source))
        Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        servers.append(server)
    primary, mirror = servers
    for route in ("fast", "bad", "offline"):
        primary.sent = mirror.sent = 0
        dest = tmp / (route + ".bin")
        result = subprocess.run([
            exe, "fetch", f"http://127.0.0.1:{primary.server_port}/slow",
            "--mirror", f"http://127.0.0.1:{mirror.server_port}/{route}",
            "--sha256", digest, "--concurrency", "2", "--name", dest.name, "--out", tmp
        ], cwd=tmp, capture_output=True, timeout=45)
        print(route, result.returncode, primary.sent, mirror.sent, flush=True)
        if route == "bad":
            assert result.returncode and b"SHA-256 mismatch" in result.stderr and not dest.exists(), result
        else:
            assert result.returncode == 0 and dest.read_bytes() == data, result
        if route == "fast":
            assert mirror.sent > primary.sent > 1
