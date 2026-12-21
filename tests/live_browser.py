"""Run after cargo build --release with Playwright Chromium, Selenium and Firefox installed."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from contextlib import ExitStack
from urllib.request import urlopen
import base64, hashlib, re, socket
import os, subprocess, tempfile, time, json, threading, shutil, sys
from playwright.sync_api import sync_playwright
from selenium import webdriver
from selenium.webdriver.firefox.service import Service

ROOT = Path(__file__).resolve().parents[1]
EXE = Path(os.environ.get("CLOUDBRIDGE_TEST_EXE", ROOT / "target/release/cloudbridge.exe")).resolve()
DATA = bytes(range(256)) * 8192


class Fixture(BaseHTTPRequestHandler):
    def do_HEAD(self):
        self.serve_file(False)

    def do_GET(self):
        self.serve_file(True)

    def serve_file(self, body):
        if self.path.endswith(".zip"):
            data = DATA
            mime = "application/octet-stream"
        else:
            data = f'<a download href="{self.path}.zip">Download</a>'.encode()
            mime = "text/html"
        pair = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
        lo, hi = (int(pair[1]), int(pair[2] or len(data)-1)) if pair else (0, len(data)-1)
        self.send_response(206 if pair else 200)
        if data is DATA:
            self.send_header("Accept-Ranges", "bytes")
            if self.path == "/chromium.zip":
                digest = base64.b64encode(hashlib.sha256(data).digest()).decode()
                self.send_header("Repr-Digest", f"sha-256=:{digest}:")
                self.send_header("Link", '</alternate.zip>; rel="duplicate"')
            if self.path == "/alternate.zip" and body:
                self.server.mirror_requested = True
                if self.headers.get("Referer") or self.headers.get("Cookie"):
                    self.server.forwarded_headers = True
        if pair:
            self.send_header("Content-Range", f"bytes {lo}-{hi}/{len(data)}")
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(hi-lo+1))
        self.end_headers()
        if not body:
            return
        try:
            for start in range(lo, hi+1, 32768):
                self.wfile.write(data[start:min(hi+1,start+32768)])
                if data is DATA:
                    time.sleep(.015)
        except OSError:
            pass

    def log_message(self, *args):
        pass


def until(check, timeout=18):
    for _ in range(timeout * 10):
        result = check()
        if result:
            return result
        time.sleep(.1)
    raise TimeoutError(str(check))


def run(browser):
    with ExitStack() as stack:
        tmp = Path(stack.enter_context(tempfile.TemporaryDirectory(ignore_cleanup_errors=True)))
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        BASE = f"http://127.0.0.1:{port}"
        ext = tmp / "extension"
        shutil.copytree(ROOT / ("extension" if browser == "chromium" else "extension-firefox"), ext)
        for f in ext.glob("*.js"):
            f.write_bytes(f.read_bytes().replace(b"127.0.0.1:8787",f"127.0.0.1:{port}".encode()))
        fixture = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Fixture))
        threading.Thread(target=fixture.serve_forever, daemon=True).start()
        stack.callback(fixture.shutdown)
        url = f"http://127.0.0.1:{fixture.server_port}/{browser}"
        cfg = tmp / "config.toml"
        subprocess.run([EXE, "init", "--path", cfg], cwd=tmp, check=True)
        settings = {"download_dir": str(tmp / "downloads"), "cache_dir": str(tmp / "cache"),
                    "repo": "avinashdet-debug/cloudbridge", "clipboard_watch": False}
        lines = cfg.read_text(encoding="utf8").splitlines()
        for i, line in enumerate(lines):
            key = line.split("=")[0].strip()
            if key in settings:
                lines[i] = f"{key} = {json.dumps(settings[key])}"
        cfg.write_text("\n".join(lines), encoding="utf8")
        log = tmp / "app.log"
        output = stack.enter_context(log.open("wb"))
        app = subprocess.Popen([EXE, "--config", cfg, "ui", "--port", str(port), "--no-open"], cwd=tmp,
                               env=dict(os.environ, CLOUDBRIDGE_HEADLESS="1"),
                               stdout=output, stderr=output)
        stack.callback(app.wait, 10)
        stack.callback(app.terminate)
        def logs():
            return log.read_text(encoding="utf8", errors="replace")
        try:
            until(lambda: BASE in logs() or app.poll() is not None)
            assert app.poll() is None, logs()
            if browser == "chromium":
                pw = stack.enter_context(sync_playwright())
                ctx = pw.chromium.launch_persistent_context(tmp / "chrome", channel="chromium",
                      headless=True, args=[f"--disable-extensions-except={ext}", f"--load-extension={ext}"])
                stack.callback(ctx.close)
                page = ctx.new_page()
                page.on("pageerror", lambda error: print("JS error", error))
                page.goto(BASE + "/chrome-setup")
                page.get_by_text("Chrome is connected",exact=True).wait_for(timeout=9000)
                assert json.loads((ext/"manifest.json").read_text())["version"] in page.locator("#detail").inner_text()
                page.goto(url)
                page.locator("a").click()
            else:
                opts = webdriver.FirefoxOptions()
                opts.add_argument("-headless")
                opts.set_preference("browser.download.folderList", 2)
                opts.set_preference("browser.download.dir", str(tmp))
                driver = webdriver.Firefox(service=Service(os.getenv("GECKODRIVER")), options=opts)
                stack.callback(driver.quit)
                addon = shutil.make_archive(str(tmp / "extension"), "zip", ext)
                driver.install_addon(addon, temporary=True)
                driver.get(url)
                time.sleep(1)
                driver.find_element("css selector", "a").click()
            confirm = until(lambda: next((line.split()[-1] for line in logs().splitlines()
                                          if line.startswith("CloudBridge window ") and "/confirm?" in line), None))
            if browser == "chromium":
                page.goto(confirm)
                page.wait_for_function("document.querySelector('#fileName').value.length > 0")
                page.locator("#openMain").uncheck()
                page.locator("#startBtn").click()
            else:
                driver.get(confirm)
                until(lambda: driver.find_element("id", "fileName").get_attribute("value"))
                driver.find_element("id", "openMain").click()
                driver.find_element("id", "startBtn").click()
            def completed():
                jobs = json.load(urlopen(BASE + "/api/jobs", timeout=5))["jobs"]
                return next((job for job in jobs if job["status"] == "completed"), None)
            job = until(completed)
            file = Path(job["save_path"])
            assert file.is_relative_to(tmp) and file.read_bytes() == DATA
            print(browser, "live extension, confirmation and download passed", file.name)
            if browser == "chromium":
                assert getattr(fixture, "mirror_requested", False), job["tuning_note"]
                assert not getattr(fixture, "forwarded_headers", False)
                assert job["hash_status"] == "verified" and "1 discovered" in job["tuning_note"], job
                print("Automatic discovery verified",job["tuning_note"])
                dash = ctx.new_page()
                errors = []
                dash.on("pageerror", lambda error: errors.append(str(error)))
                dash.goto(BASE)
                dash.locator("#kpiDoneCount").filter(has_text="1 completed").wait_for(timeout=8000)
                assert not errors, errors
                saved = tmp / "jobs.json"
                until(lambda: saved.is_file() and saved.with_suffix(".json.bak").is_file())
                until(lambda: any(j["status"]=="completed" for j in json.loads(saved.read_text(encoding="utf8"))))
        except Exception:
            print(logs()[-1500:])
            raise


if __name__ == "__main__":
    for browser in sys.argv[1:] or ["chromium", "firefox"]:
        run(browser)
