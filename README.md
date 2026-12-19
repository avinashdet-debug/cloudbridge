# CloudBridge

Open-source **Windows-first Rust downloader** designed for **temporary Wi-Fi or local LAN connections** paired with **fast free cloud workers**.

> **How it actually works (no physics myths):**  
> A remote server can't bypass the speed limit of your physical Wi-Fi link or magically push data with zero connection. Instead, CloudBridge maximizes what's *actually* possible:
> 1. **Offloads the slow/long fetch to a free fast cloud runner** (e.g., GitHub Actions, Oracle Cloud Always Free VPS) while your PC goes offline.
> 2. **Shrinks the bytes before they touch your Wi-Fi** (optional archive filtering + `zstd` compression + SHA-256 content-addressed chunk deduplication).
> 3. **Survives dropped temporary Wi-Fi** with parallel HTTP Range segments, persistent resume state, exponential backoff, and per-chunk SHA-256 verification.
> 4. **Supports zero-internet local transfer** via Wi-Fi/LAN peer sharing (`serve-lan`) or USB sneakernet import (`unpack`).

---

## Features

- **Direct Fast Download (`fetch`)** — parallel HTTP Range downloader with persistent `.cbstate.json` resume across Wi-Fi disconnects.
- **Free Cloud Worker (`cloud-submit` / `cloud-status`)** — dispatches `.github/workflows/cloud-fetch.yml` to fetch, filter, `zstd`-compress, chunk, and publish a SHA-256 `manifest.json` release.
- **Manifest Pull (`pull`)** — checks local content-addressed cache first (dedup), tries an optional local Wi-Fi/LAN peer next (zero internet used), then pulls only missing chunks in parallel from the cloud.
- **Fastest Server Benchmark (`bench`)** — measures TTFB latency and real streamed throughput (Mbps) across your configured cloud/CDN/LAN endpoints and ranks them fastest-first.
- **Local Wi-Fi / LAN Peer Server (`serve-lan`)** — share cached chunks & manifests with another PC on the same Wi-Fi/hotspot without hitting the internet twice.
- **Offline USB Import (`unpack`)** — verify chunks from a folder/USB drive, decompress `zstd`, and verify full-file SHA-256 atomically.
- **Offline-Capable Local Web UI (`ui`)** — single-binary dark dashboard served on `http://127.0.0.1:8787` (no external CDN dependencies).

---

## Build on Windows (or Download Pre-Built Release)

Download the latest **`cloudbridge-v*-windows-x64.zip`** directly from **[GitHub Releases](https://github.com/avinashdet-debug/cloudbridge/releases)** (includes `cloudbridge.exe`, silent launcher, and the Chrome/Edge extension) — or build from source:

Requires Rust (`cargo` / `rustc`).

```powershell
cargo build --release
```

The single native binary will be at:
```text
target\release\cloudbridge.exe
```

---

## Quick Start (Simple IDM Style — No CLI Needed)

1. Double-click **`Start-CloudBridge-Hidden.vbs`** for silent launch (or **`Start-CloudBridge.bat`** to see logs, or run `target\release\cloudbridge.exe`).
2. The **CloudBridge IDM Dashboard** opens automatically at `http://127.0.0.1:8787`.
3. Paste any URL into the top bar and press **Enter** — click any row to watch the live multi-segment thread map & speed graph.

### Add the Extension to Any Browser (IDM-Style Popup Dialog)
**Chrome / Edge / Brave / Opera / Vivaldi / Arc:**
1. Open `chrome://extensions` (or `edge://extensions`, `brave://extensions`, `opera://extensions`, `vivaldi://extensions`).
2. Enable **Developer mode** (top-right).
3. Click **Load unpacked** and select **`extension`** inside your CloudBridge install folder (`%LOCALAPPDATA%\Programs\CloudBridge\extension` or this repo).

**Firefox / Zen / LibreWolf / Floorp:**
1. Open `about:debugging#/runtime/this-firefox`.
2. Click **Load Temporary Add-on…** and select **`extension-firefox\manifest.json`**.

Now every download pops up the native **CloudBridge — Download File Info** dialog (**Start Download**, **Download Later**, **Cancel**) without opening a browser tab!

---

## Advanced CLI (Optional)

### 1. Initialize config
```powershell
cloudbridge init
```
Edit `config.toml` to customize `download_dir`, `cache_dir`, `concurrency`, `endpoints`, and optional `[github]` repo settings.

### 2. Benchmark the fastest server on your current Wi-Fi
```powershell
cloudbridge bench
```

### 3. Open the local Web Dashboard
```powershell
cloudbridge ui
```

### 4. Direct download with temporary Wi-Fi resume
```powershell
cloudbridge fetch https://example.com/large-file.iso --concurrency 8
```
If Wi-Fi drops, re-run the exact same command and it resumes unfinished segments automatically.

### 5. Use the free GitHub Actions cloud worker
1. Fork or clone **[avinashdet-debug/cloudbridge](https://github.com/avinashdet-debug/cloudbridge)** (keeping `.github/workflows/cloud-fetch.yml`).
2. Set `github.repo = "avinashdet-debug/cloudbridge"` (or your fork) in `config.toml` or inside **Settings**.
3. Set your token in PowerShell: `$env:GITHUB_TOKEN = "ghp_..."` (needs `actions:write` / `repo` scope).
4. Submit a job (your PC can disconnect right after):
   ```powershell
   cloudbridge cloud-submit https://example.com/dataset.tar.gz --extract-subpath "models/" --zstd-level 9
   ```
5. Check status & grab the manifest URL when your Wi-Fi reconnects:
   ```powershell
   cloudbridge cloud-status
   cloudbridge pull "https://github.com/your-username/cloudbridge/releases/download/cb-XXXX/file.manifest.json"
   ```

### 6. Zero-internet LAN / Wi-Fi sharing
On PC A (which already has the chunks):
```powershell
cloudbridge serve-lan --bind 0.0.0.0:9090
```
On PC B (on the same Wi-Fi/hotspot):
```powershell
cloudbridge pull path\or\url\to\file.manifest.json --lan-peer http://192.168.1.50:9090
```

### 7. Offline USB / folder import
```powershell
cloudbridge pack my-large-file.bin --out D:\usb_transfer --chunk-mb 16 --zstd-level 6
# On the offline Windows PC:
cloudbridge unpack D:\usb_transfer\my-large-file.bin.manifest.json --out C:\Downloads
```

---

## Using Other Free Cloud Backends
CloudBridge's manifest format is completely cloud-agnostic (`version`, `file_name`, `original_sha256`, `chunks`, `base_url`). You can run `cloudbridge pack` on:
- **Oracle Cloud Always Free VPS** (host chunks over Nginx/Caddy or `cloudbridge serve-lan`)
- **Cloudflare R2** (10 GB free storage, zero egress fees)
- **Any static HTTP/S3 host or local router/NAS**

---

## License
MIT — open source. Please follow the Terms of Service of whichever cloud provider you use.
