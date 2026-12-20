"""Offline, sequential throughput test. Peak temporary disk use is one test file."""
import argparse
from contextlib import ExitStack
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import threading
import time

BLOCK = hashlib.shake_256(b"CloudBridge reproducible test file v1").digest(1024 * 1024)


def blocks(offset, count):
    while count:
        start = offset % len(BLOCK)
        chunk = BLOCK[start:start + count]
        yield chunk
        count -= len(chunk)
        offset += len(chunk)


class Origin(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def serve_data(self, head):
        size = int(self.path.strip("/"))
        match = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
        start, end = 0, size - 1
        if match:
            start = int(match[1])
            end = int(match[2] or end)
        self.send_response(206 if match else 200)
        self.send_header("Content-Length", str(end - start + 1))
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("ETag", f'"test-v1-{size}"')
        if match:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.end_headers()
        if not head:
            for data in blocks(start, end - start + 1):
                self.wfile.write(data)

    def do_HEAD(self):
        self.serve_data(True)

    def do_GET(self):
        self.serve_data(False)

    def handle(self):
        try:
            super().handle()
        except (ConnectionResetError, BrokenPipeError, ConnectionAbortedError):
            pass


def benchmark():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executables", nargs="+", type=Path)
    parser.add_argument("--sizes", nargs="+", type=int, default=[100, 1000, 5000], help="decimal MB")
    parser.add_argument("--rounds", type=int, default=1)
    args = parser.parse_args()
    with ExitStack() as stack:
        work = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        if shutil.disk_usage(work).free < (max(args.sizes) + 1024) * 1_000_000:
            raise RuntimeError("Need enough space for one file and 1 GB of free space")
        server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Origin))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        config = work / "config.toml"
        config.write_text("concurrency = 16\nauto_concurrency = true\nmax_retries = 1\n")
        path = work / "data.bin"
        for mb in args.sizes:
            size = mb * 1_000_000
            expected = hashlib.sha256()
            for data in blocks(0, size):
                expected.update(data)
            for trial in range(args.rounds):
                for exe in args.executables[::1 if trial % 2 == 0 else -1]:
                    url = f"http://127.0.0.1:{server.server_port}/{size}"
                    start = time.perf_counter()
                    result = subprocess.run([exe.resolve(), "--config", config, "fetch", url,
                                             "--out", work, "--name", path.name],
                                            capture_output=True, cwd=work, timeout=300)
                    seconds = time.perf_counter() - start
                    if result.returncode:
                        raise RuntimeError(result.stderr.decode(errors="replace"))
                    with path.open("rb") as file:
                        actual = hashlib.file_digest(file, "sha256")
                    if path.stat().st_size != size or actual.digest() != expected.digest():
                        raise RuntimeError(f"Incorrect file from {exe}")
                    print(json.dumps(dict(build=exe.name, mb=mb, trial=trial+1,
                                          seconds=round(seconds, 4), MBps=round(mb/seconds, 2),
                                          sha256=actual.hexdigest())), flush=True)
                    path.unlink()


if __name__ == "__main__":
    benchmark()
