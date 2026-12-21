"""Exercise queue save failure and recovery with a disposable headless UI."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.request import Request, urlopen


def wait_for(check):
    for _ in range(100):
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(.1)
    raise AssertionError("Queue did not reach expected state")


def run(exe, case):
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        cfg = root / "config.toml"
        subprocess.run([exe, "init", "--path", cfg], cwd=root, check=True)
        settings = {"download_dir": str(root / "downloads"), "cache_dir": str(root / "cache"),
                    "clipboard_watch": False}
        lines = cfg.read_text(encoding="utf8").splitlines()
        for i, line in enumerate(lines):
            key = line.partition("=")[0].strip()
            if key in settings:
                lines[i] = f"{key} = {json.dumps(settings[key])}"
        cfg.write_text("\n".join(lines), encoding="utf8")
        main, backup = root / "jobs.json", root / "jobs.json.bak"
        if case != "retry":
            main.write_bytes(b"[")
            backup.write_bytes(b"[]" if case == "recover" else b"bad")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}/api/jobs"

        def warning():
            with urlopen(url, timeout=2) as result:
                return json.load(result)["queue_warning"]

        app = subprocess.Popen([exe, "--config", cfg, "ui", "--port", str(port), "--no-open"],
                               cwd=root, env=dict(os.environ, CLOUDBRIDGE_HEADLESS="1"))
        try:
            wait_for(lambda: app.poll() is None and (warning() is None if case == "retry" else bool(warning())))
            if case == "retry":
                assert warning() is None
                backup.mkdir()
            elif case == "recover":
                assert "recovered" in warning()
            else:
                assert "unreadable" in warning()
            request = Request(url + "/clear-completed", data=b'{"delete_files":false}',
                              headers={"Content-Type": "application/json"})
            with urlopen(request, timeout=5) as result:
                assert result.status == 200
            if case == "retry":
                assert "Retrying" in warning()
                backup.rmdir()
            if case == "blocked":
                assert main.read_bytes() == b"[" and backup.read_bytes() == b"bad"
            else:
                wait_for(lambda: warning() is None and backup.is_file())
                assert main.read_bytes() == backup.read_bytes() == b"[]"
            print("PASS", case)
        finally:
            app.terminate()
            app.wait(10)


if __name__ == "__main__":
    for scenario in ("retry", "recover", "blocked"):
        run(Path(sys.argv[1]).resolve(), scenario)
