"""Local integration test. Optional second argument is the previous release executable."""
import base64
import hashlib
import re
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

current = Path(sys.argv[1]).resolve()
previous = Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else None
payload = bytes(range(256)) * 49152
sha = hashlib.sha256(payload)
digest = base64.b64encode(sha.digest()).decode()
size = len(payload)


class Origin(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_HEAD(self):
        self.respond(False)

    def do_GET(self):
        self.respond(True)

    def respond(self, body):
        primary = self.path == "/file"
        if not primary and (self.headers.get("Cookie") or self.headers.get("Referer")):
            self.server.leak = True
        if not primary and self.server.mode == "unavailable":
            self.send_error(503)
            return
        pair = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range",""))
        lo, hi = (int(pair[1]),int(pair[2] or size-1)) if pair else (0,size-1)
        self.send_response(206 if pair else 200)
        self.send_header("Accept-Ranges","bytes")
        self.send_header("Content-Length",str(hi-lo+1))
        if primary:
            self.send_header("Link", '</fast>; rel="duplicate"; pri=1, </fast>; rel=duplicate')
            if self.server.mode == "legacy":
                self.send_header("Digest","SHA-256="+digest)
            elif self.server.mode != "missing":
                self.send_header("Repr-Digest",f"sha-256=:{digest}:")
        if pair:
            self.send_header("Content-Range",f"bytes {lo}-{hi}/{size}")
        self.end_headers()
        if not body:
            return
        self.server.count[self.path] += hi-lo+1
        try:
            for i in range(lo,hi+1,65536):
                if self.server.mode == "timed":
                    time.sleep(.024 if primary else .003)
                data = payload[i:min(i+65536,hi+1)]
                if not primary and self.server.mode == "corrupt":
                    data = bytes(len(data))
                self.wfile.write(data)
        except OSError:
            pass


with ThreadingHTTPServer(("127.0.0.1",0),Origin) as server, tempfile.TemporaryDirectory() as tmp:
    threading.Thread(target=server.serve_forever,daemon=True).start()
    base = f"http://127.0.0.1:{server.server_port}"
    folder = Path(tmp)
    config = folder/"test.toml"
    subprocess.run([current,"init","--path",config],check=True,cwd=tmp)
    settings = config.read_text(encoding="utf8").replace("tail_hedging = true","tail_hedging = false")
    assert "auto_mirrors = true" in settings

    def run(binary, mode, manual=False):
        server.mode,server.count,server.leak = mode,Counter(),False
        config.write_text(settings.replace("auto_mirrors = true","auto_mirrors = false")
                          if mode == "disabled" else settings,encoding="utf8")
        path = folder/"sample.bin"
        if path.exists():
            path.unlink()
        cmd = [binary,"--config",config,"fetch",base+"/file","--concurrency","2","--out",folder,"--name",path.name]
        if manual:
            cmd.extend(["--mirror",base+"/fast","--sha256",sha.hexdigest()])
        start=time.monotonic()
        result = subprocess.run(cmd,cwd=tmp,capture_output=True,timeout=30)
        elapsed=time.monotonic()-start
        assert not server.leak
        if mode == "corrupt":
            assert result.returncode and b"SHA-256 mismatch" in result.stderr and not path.exists(), result
        else:
            assert result.returncode == 0 and path.read_bytes()==payload, result
        if mode in ["disabled","missing"] or (binary==previous and not manual):
            assert server.count["/fast"] == 0
        elif mode != "unavailable":
            assert server.count["/fast"]>0 and server.count["/file"]>0
            if binary==current and not manual and mode!="corrupt":
                assert b"1 discovered" in result.stdout and b"verified" in result.stdout, result
        print(binary.name,mode,"manual" if manual else "default",round(elapsed,3),dict(server.count),flush=True)
        return elapsed

    for mode in ("legacy","normal","missing","disabled","unavailable","corrupt"):
        run(current,mode)
    if previous:
        results = {"original":[], "previous_manual":[], "automatic":[]}
        for _ in range(3):
            for label,binary,manual in [("original",previous,False),("previous_manual",previous,True),("automatic",current,False)]:
                results[label].append(run(binary,"timed",manual))
        for label,samples in results.items():
            median=statistics.median(samples)
            print(label,round(median,3),"seconds",round(size*8/median/1e6,2),"Mbps")
    server.shutdown()
