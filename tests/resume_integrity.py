"""Regression check for preserving one file version across retries and restarts.

Run with Python 3 and the path to a CloudBridge executable. Only loopback requests
and temporary files are used. A nonzero exit means a case failed.
"""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import tempfile
import threading

SIZE = 2 * 1024 * 1024
NEW = b"B" * SIZE


class Origin(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.send_response(200)
        self.send_header("Content-Length", str(SIZE))
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()

    def do_GET(self):
        requested = self.headers.get("Range")
        start, end = 0, SIZE - 1
        if requested:
            lo, hi = requested.removeprefix("bytes=").split("-")
            start, end = int(lo), int(hi or end)
        with self.server.lock:
            old = self.server.old
            if old and self.server.automatic:
                self.server.old = False
        count = end - start + 1
        self.send_response(206 if requested else 200)
        if requested:
            self.send_header("Content-Range", f"bytes {start}-{end}/{SIZE}")
        self.send_header("Content-Length", str(count))
        self.end_headers()
        try:
            self.wfile.write(b"A" * (count // 2) if old else NEW[start:end + 1])
        except OSError:
            pass


def check(exe, workers, automatic, verified):
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Origin) as server:
        server.lock = threading.Lock()
        server.old, server.automatic = True, automatic
        threading.Thread(target=server.serve_forever, daemon=True).start()
        folder = Path(tmp)
        destination = folder / "sample.bin"
        cfg = folder / "test.toml"
        cfg.write_text(f"max_retries = {2 if automatic else 0}\nretry_backoff_secs = 1\n")
        cmd = [exe, "--config", cfg, "fetch", f"http://127.0.0.1:{server.server_port}/file.bin",
               "--concurrency", str(workers), "--out", folder, "--name", destination.name]
        if verified:
            cmd.extend(["--sha256", hashlib.sha256(NEW).hexdigest()])

        def invoke():
            return subprocess.run(cmd, cwd=folder, capture_output=True, timeout=20)

        try:
            if not automatic:
                first = invoke()
                if first.returncode == 0 or destination.exists():
                    raise RuntimeError("Incomplete first transfer was accepted")
                server.old = False
            result = invoke()
            if not verified and result.returncode != 0:
                raise RuntimeError(result.stderr.decode(errors="replace"))
            data = destination.read_bytes() if destination.exists() else None
            if data == NEW and result.returncode == 0:
                return True, "complete new version"
            if data is None and result.returncode != 0:
                return True, "no output, transfer rejected: " + result.stderr.decode(errors="replace").strip()[:100]
            return False, f"exit {result.returncode}, stale bytes {(data or b'').count(b'A')}, size {len(data or b'')}"
        finally:
            server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    args = parser.parse_args()
    failures = 0
    for automatic in (False, True):
        for workers in (1, 4):
            for verified in (False, True):
                passed, detail = check(args.executable.resolve(), workers, automatic, verified)
                failures += int(not passed)
                print("PASS" if passed else "FAIL", "retry" if automatic else "restart",
                      f"workers={workers} expected_hash={verified}", detail, flush=True)
    raise SystemExit(int(bool(failures)))
