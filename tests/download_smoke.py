"""Run with python tests/download_smoke.py after cargo build --release."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "target/release" / ("cloudbridge.exe" if sys.platform == "win32" else "cloudbridge")
DATA = bytes(range(251)) * 9000


class Origin(BaseHTTPRequestHandler):
    interrupt = True
    resumed = False

    def do_HEAD(self):
        self.send_response(200)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(len(DATA)))
        self.end_headers()

    def do_GET(self):
        requested = self.headers.get("Range")
        start, end = 0, len(DATA) - 1
        if requested:
            first, last = requested.removeprefix("bytes=").split("-")
            start, end = int(first), int(last or end)
            if self.path == "/resume" and start > 0:
                Origin.resumed = True
        self.send_response(206 if requested else 200)
        if requested:
            offset = start + int(self.path == "/wrong" and end > 0)
            self.send_header("Content-Range", f"bytes {offset}-{end}/{len(DATA)}")
        self.send_header("Content-Length", str(end - start + 1))
        self.end_headers()
        if self.path == "/resume" and Origin.interrupt and end > 0:
            Origin.interrupt = False
            end = 200000
        try:
            self.wfile.write(DATA[start:end + 1])
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass


def run():
    with ExitStack() as stack:
        tmp = stack.enter_context(tempfile.TemporaryDirectory())
        server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Origin))
        Origin.interrupt, Origin.resumed = True, False
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        config = Path(tmp, "test.toml")
        subprocess.run([EXE, "init", "--path", config], check=True, cwd=tmp)
        lines = config.read_text(encoding="utf8").splitlines()
        config.write_text("\n".join("max_retries = 0" if line.startswith("max_retries =")
                                    else line for line in lines), encoding="utf8")

        def fetch(route, concurrency, success):
            url = f"http://127.0.0.1:{server.server_port}/{route}"
            result = subprocess.run([EXE, "--config", config, "fetch", url, "--out", tmp,
                                     "--name", route + ".bin", "--concurrency", str(concurrency)],
                                    cwd=tmp, timeout=30, capture_output=True)
            assert (result.returncode == 0) == success, (result.stdout, result.stderr)

        fetch("parallel", 4, True)
        assert Path(tmp, "parallel.bin").read_bytes() == DATA
        fetch("resume", 1, False)
        assert not Path(tmp, "resume.bin").exists()
        fetch("resume", 1, True)
        assert Origin.resumed and Path(tmp, "resume.bin").read_bytes() == DATA
        assert not Path(tmp, "resume.bin.cbstate.json").exists()
        original = Path(tmp, "wrong.bin")
        original.write_bytes(b"original")
        fetch("wrong", 4, False)
        assert original.read_bytes() == b"original"
        # An unrelated leftover prefix must never be prepended to a different resource.
        Path(tmp, "fresh.bin.part").write_bytes(b"stale")
        fetch("fresh", 1, True)
        assert Path(tmp, "fresh.bin").read_bytes() == DATA
        print("Passed parallel transfer, interrupted resume and wrong-range rejection")


if __name__ == "__main__":
    run()
