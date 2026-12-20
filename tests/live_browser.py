"""Run after cargo build --release with Playwright Chromium, Selenium and Firefox installed."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from contextlib import ExitStack
from urllib.request import urlopen
import os, subprocess, tempfile, time, json, threading, shutil, sys
from playwright.sync_api import sync_playwright
from selenium import webdriver
from selenium.webdriver.firefox.service import Service

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "target/release/cloudbridge.exe"
BASE = "http://127.0.0.1:8787"
DATA = bytes(range(256)) * 8192


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.endswith(".zip"):
            data = DATA
            mime = "application/octet-stream"
        else:
            data = f'<a download href="{self.path}.zip">Download</a>'.encode()
            mime = "text/html"
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        try:
            for start in range(0, len(data), 32768):
                self.wfile.write(data[start:start + 32768])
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
        app = subprocess.Popen([EXE, "--config", cfg, "ui", "--no-open"], cwd=tmp,
                               env=dict(os.environ, CLOUDBRIDGE_HEADLESS="1"),
                               stdout=output, stderr=output)
        stack.callback(app.wait, 10)
        stack.callback(app.terminate)
        def logs():
            return log.read_text(encoding="utf8", errors="replace")
        try:
            until(lambda: "127.0.0.1:8787" in logs() or app.poll() is not None)
            assert app.poll() is None, logs()
            if browser == "chromium":
                pw = stack.enter_context(sync_playwright())
                ext = ROOT / "extension"
                ctx = pw.chromium.launch_persistent_context(tmp / "chrome", channel="chromium",
                      headless=True, args=[f"--disable-extensions-except={ext}", f"--load-extension={ext}"])
                stack.callback(ctx.close)
                page = ctx.new_page()
                page.on("pageerror", lambda error: print("JS error", error))
                page.goto(url)
                page.locator("a").click()
            else:
                opts = webdriver.FirefoxOptions()
                opts.add_argument("-headless")
                opts.set_preference("browser.download.folderList", 2)
                opts.set_preference("browser.download.dir", str(tmp))
                driver = webdriver.Firefox(service=Service(os.getenv("GECKODRIVER")), options=opts)
                stack.callback(driver.quit)
                addon = shutil.make_archive(str(tmp / "extension"), "zip", ROOT / "extension-firefox")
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
                dash = ctx.new_page()
                errors = []
                dash.on("pageerror", lambda error: errors.append(str(error)))
                dash.goto(BASE)
                dash.locator("#kpiDoneCount").filter(has_text="1 completed").wait_for(timeout=8000)
                assert not errors, errors
                cloud = json.load(urlopen(BASE + "/api/cloud/jobs", timeout=30))
                print("GitHub", cloud["ok"], cloud["errors"], len(cloud["runs"]), len(cloud["releases"]))
                assert cloud["ok"]
        except Exception:
            print(logs()[-1500:])
            raise


if __name__ == "__main__":
    for browser in sys.argv[1:] or ["chromium", "firefox"]:
        run(browser)
