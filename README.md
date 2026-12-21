<div align="center">

# CloudBridge

**High-speed, open-source Windows download manager written in Rust.**  
Multi-segment acceleration · Adaptive auto-tuning · Browser extensions · LAN/USB offline transfer · Verified mirror discovery

[![Release](https://img.shields.io/github/v/release/avinashdet-debug/cloudbridge?include_prereleases&style=flat-square&color=38bdf8)](https://github.com/avinashdet-debug/cloudbridge/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/avinashdet-debug/cloudbridge/release.yml?branch=main&style=flat-square&label=Windows%20CI)](https://github.com/avinashdet-debug/cloudbridge/actions)
[![License: MIT](https://img.shields.io/badge/License-MIT-34d399?style=flat-square)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Built%20with-Rust-f97316?style=flat-square)](https://www.rust-lang.org/)

### CloudBridge v0.9.5 · Windows release candidate

</div>

---

## Overview

**CloudBridge** is a lightweight, privacy-first, open-source desktop download manager built in pure Rust (`tokio`, `reqwest` with `rustls`, `axum`, `zstd`, `sha2`, Win32 tray API). It pairs a native standalone desktop window and Windows system tray icon with Chromium and Firefox browser extensions, conditional HTTP resume and checksum verification.

> **Reality Check:** No software can bypass your ISP plan's physical bandwidth limit or transfer internet bytes onto your PC with zero network usage. CloudBridge maximizes *real* speed and reliability through parallel range streaming, adaptive concurrency tuning, conditional resume, deduplication, compression, and local LAN/USB sharing.

---

## Key Features

### Acceleration & Reliability
- **Turbo Multi-Segment Engine (1–32 threads)** — persistent HTTP Range streaming with lock-free positional disk writes (`FileExt::seek_write` on Windows). Zero RAM buffering and zero lost progress if Wi-Fi drops.
- **Dynamic Work-Stealing** — when a thread finishes its byte slice early, it splits the largest remaining active slice in half to eliminate tail slowdowns.
- **Adaptive Auto-Concurrency & Domain Speed Memory** — starts at `4` threads and scales `4 → 8 → 16 → 24 → 32` while throughput climbs; remembers each hostname's proven optimal thread count and speed in `host_profiles.json` (zero URLs, filenames, or cookies stored).
- **Speculative Tail Hedging** — races a duplicate HTTP Range request on the final 1–2 stalled slices (`< 25%` avg speed, `256 KB–4 MB` remaining) with per-slice write locking to eliminate slow-tail hangs.
- **Latency-Aware Smart Auto-QoS** *(opt-in)* — samples ping RTT while downloading, smoothly eases bandwidth on latency spikes (calls/gaming/browsing), and recovers automatically once quiet.
- **Smart Cross-Mirror Content Dedup** — tracks strong `ETag` + byte size on completed files and warns when an identical file is already saved on disk from a different URL or mirror.
- **Multi-Mirror Racing** — use additional URLs for the same file and a trusted SHA-256 digest. With range support, at least 1 MiB and multiple workers, the engine starts with 512 KiB ranges and adjusts them up to 16 MiB using measured speed, load and failures. Without a checksum, only the original source is used.
- **Automatic mirror discovery** uses Link headers with rel=duplicate and a SHA-256 checksum from Repr-Digest, Digest or the user. It reads the successful HTTPS probe response and tries up to eight advertised alternatives. Mirrors do not receive the browser's cookie or referrer. The server can learn your IP address. Disable this in Settings with “Discover verified mirrors automatically”. Discovery is off for an explicit CloudBridge proxy. Loopback fixtures may advertise same-origin paths only. Redirect-only metadata and external search services are not used.
- **Duplicate-Download Guard** — prevents accidental double-downloads by exact URL, base path (even when signed query tokens rotate), and filename.
- **Refresh Expired Download Link** — paste a fresh signed URL into any paused/failed download to retry the download. A new URL requires a matching expected checksum to reuse saved HTTP progress.

### Desktop Experience & Queue Control
- **Native Standalone App Window & Custom Modals** — opens in its own dedicated window (no browser tabs or address bar) via `CloudBridge` Desktop / Start Menu shortcuts, with dark-mode in-app confirmation and prompt dialogs (zero raw `127.0.0.1:8787 says` browser popups).
- **Windows System Tray Icon** — stays beside the clock when closed, with right-click controls for **Open CloudBridge**, **Pause All Downloads**, **Resume All Downloads**, **Open Downloads Folder**, **Browser Extensions Folder**, and **Exit**.
- **Full Queue Management** — `Select All` & row checkboxes, bulk **Resume / Pause / Delete Selected**, **Clear Completed**, **Clear All**, optional **Also delete files**, **Search & Sort**, and **Batch URL import** (paste list or `.txt` file).
- **Drag-and-Drop URLs** — drop any link straight onto the CloudBridge window.
- **Max Simultaneous Downloads** — configurable concurrency limit (`1–16` files at once) with automatic **Queued** state promotion.
- **Auto-Sort Category Folders** *(optional)* — automatically organizes downloads into `Videos & Audio`, `Compressed`, `Programs`, `Documents`, and `General`.
- **Bandwidth Limiter & Off-Peak Scheduler** — live token-bucket speed cap (Mbps) and local-time schedule window (supports overnight windows like `01:00–06:00`).
- **SHA-256 Verification** — automatic digest computation (≤ 128 MB) and optional expected-hash check with click-to-copy badge.
- **Persistent Queue & Reconnect Auto-Resume** — saves queue state atomically to `%LOCALAPPDATA%\CloudBridge\jobs.json` and auto-resumes failed network jobs when Wi-Fi returns.
- **Auto-Extract Archives & Completion Actions** *(optional)* — automatically extracts `.zip`/`.tar*` archives (skipped on SHA-256 mismatch) and supports optional Sleep/Shutdown when all queued transfers finish.
- **Phone Remote Control** *(optional)* — PIN-protected local Wi-Fi web UI (`:8788/remote`) to monitor speed, pause/resume, and queue links from your phone.
- **Smart Link Grabber & Metalink Support** — extract deduplicated `http(s)` links from pasted text or import `.meta4`/`.metalink` XML with ranked mirrors and SHA-256 digests.
- **Non-DRM HLS (`.m3u8`) & MPEG-DASH (`.mpd`) Downloaders (Resumable)** — native pure-Rust engines select the highest-bandwidth video & audio variants from unencrypted playlists, download segments in parallel (up to 16 threads) with exact segment-level resume, reject DRM manifests cleanly, and merge/mux atomically.
- **Native FTP (`ftp://`) Engine** — pure-Rust async FTP client with anonymous or `user:pass@` login (credentials kept strictly in memory), `EPSV`/`PASV`, `SIZE`, and exact-byte `REST` resume.
- **Site Grabber / Multi-Level Same-Origin Spider** — scan any webpage or open-directory listing right inside **Add / Cloud → Site Grabber** (or from the browser right-click menu), optionally crawl depth `2` across up to 8 same-origin subpages, filter with quick preset pills (`Videos`, `Archives`, `ISOs & Apps`, `Docs`), and batch-queue in one click.
- **Opt-In Clipboard URL Watcher & CLI `capture` Command** — watches copied `http(s)`/`ftp`/`magnet:` download URLs using zero-idle Win32 `GetClipboardSequenceNumber()`, and adds `cloudbridge capture <url>` (plus optional `magnet:` protocol registration during setup).
- **Clean Uninstall & Session-Safe Single Window** — clears temporary `app_window`/`confirm_window` browser caches on every launch and uninstall (preventing stacked duplicate windows), and optionally prompts to reset saved settings/history without touching your downloaded files.
- **Optional FFmpeg 1-Click Helper & Remux/Convert** — auto-detects FFmpeg to mux DASH video+audio into `.mp4`, optionally auto-remux HLS `.ts → .mp4`, convert media to `.mp4` / `.mp3` from the Inspector, or install FFmpeg in one click via `winget` from Settings.
- **Verified In-App Auto-Updater & Dual CI Matrix** — checks GitHub Releases, strictly verifies the installer's SHA-256 against `SHA256SUMS-windows.txt` (or asset `digest`) before launching silent upgrade, and CI builds both the compact standard binary and a `--features torrent` edition.
- **Antivirus Scan Hook (Windows Defender / Custom AV)** — opt-in auto-scan and one-click **Scan AV** button using built-in Windows Defender (`MpCmdRun.exe`) or any custom CLI scanner, showing live `AV Clean` / `THREAT!` badges.
- **Queue Priority, Disk-Space Guard, Conflict Mode & Live Proxy** — set `high` / `normal` / `low` priority per job, check free drive space before large downloads, auto-rename colliding filenames (`file (1).ext`), configure a live HTTP/HTTPS proxy without restarting, and run on-demand GitHub Releases update checks.
- **Per-File Speed Limits** — cap or uncap individual downloads live from the Inspector (**Limit**) while keeping your global speed limit independent.
- **Live System Tray Tooltip** — hover over the tray icon beside the clock to see live progress percentage, active count, and Mbps speed.
- **Optional BitTorrent / `magnet:` Engine** — compile with `--features torrent` (powered by pure-Rust `librqbit`) for legal, open-source torrents like Linux ISOs and public datasets.
- **Automated Test Suite** — `cargo test` unit and integration tests run in GitHub Actions CI covering Range integrity, `200 OK` rejection, Clipboard URL filtering, Domain Speed Memory, Latency-Aware Auto-QoS, resumable HLS & DASH, FTP `REST` resume, multi-level Site Grabber, Metalink parsing, manifest traversal guards, and Windows filename sanitization.
- **WinGet & Code Signing Ready** — includes validated WinGet v1.9.0 manifests (`packaging/winget/`) and a SignPath signing workflow with signature and timestamp checks (see `packaging/SIGNING_AND_WINGET.md`).
- **Completion Chime** — optional subtle audio alert and toast notification when a transfer finishes.

### All-Browser Extension Support
- **Chromium Browsers** (`extension/`): Google Chrome, Microsoft Edge, Brave, Opera, Vivaldi, and Arc.
- **Gecko Browsers** (`extension-firefox/`): Mozilla Firefox, Zen, LibreWolf, and Floorp.
- **Download File Info Popup** — intercepts downloads and opens a compact native confirmation dialog (**Start Download**, **Download Later**, **Cancel**) instead of redirecting to a browser tab.
- **Session-Aware Headers** — securely forwards `Referer`, `User-Agent`, and `Cookie` to `127.0.0.1:8787` (kept strictly in RAM, never written to disk).
- **Header Sniffer & Badge** — detects direct media and large attachments on the current page.
- **Floating Video Button** — clean Shadow DOM download pill over direct `http(s)` `<video>` tags and standard unencrypted HLS (`.m3u8`) / DASH (`.mpd`) streams.
- **Hold-Key Overrides, `magnet:` Capture & LNA Support** — hold **`Alt`** while clicking any link to bypass CloudBridge for that single click, hold **`Shift`** to force-capture links below `minSizeMb`, intercept `magnet:` link clicks directly, return `Access-Control-Allow-Private-Network: true` for modern Chromium Local Network Access, and surface `lastCaptureError` in the popup instead of failing silently.
- **Right-Click Site Grabber** — grab and batch-queue all downloadable links from any webpage directly from the browser context menu.
- **Site Exclusions & Min-Size Filter** — skip specific domains or files below a chosen MB threshold right from the extension popup.

*(Note: YouTube and encrypted/DRM-protected media are intentionally excluded.)*

### Project history, deduplication and offline transfers
- GitHub integration reads workflow and release history. The previous URL submission command and relay workflow have been retired. Public release assets are visible to anyone with repository access.
- **Cloudflare R2 & Oracle Always Free Ready** — plug in your R2 public URL or Oracle Always Free peer directly inside **Settings** for automatic benchmarking and chunk pulls.
- **Local LAN / Wi-Fi Peer Server (`serve-lan`)** — share cached chunks across devices on the same Wi-Fi/hotspot with zero internet data used.
- **Offline USB Import (`pack` / `unpack`)** — compress, split, transport by USB drive, verify SHA-256, and reassemble atomically on an offline PC.

---

## Installation (Windows)

### Option 1 — Windows installer (unsigned preview)

1. Finish active downloads and exit previous CloudBridge copies from the tray. Run the supplied CloudBridge-Setup-v0.9.5.exe. The default install folder is %LOCALAPPDATA%\Programs\CloudBridge.
2. On Finish, leave the launch and Chrome check selected. Silent installs skip both. Use the new CloudBridge shortcut, especially if you still have an older portable copy.
3. Chrome opens http://127.0.0.1:8787/chrome-setup in the active profile. If connected, the page shows the app version, extension version and automatic capture preference.
4. If there is no response, check chrome://extensions. Reload an existing unpacked copy if it points to the installed folder. For a new copy, enable Developer mode and choose Load unpacked, then select the extension folder shown on the setup page. Keep only one copy enabled. Use Check again after making changes.
5. If Chrome was not found, open the setup URL manually while CloudBridge is running. Start Menu → Setup Browser Extensions also includes help for other browsers.

This preview does not install a Chrome extension silently. The extension requests broad site and download permissions. Review these before enabling it. To uninstall, use Windows Installed apps and remove the unpacked extension from Chrome separately.

### Option 2 — Build From Source
Requires Rust (`stable`). On Windows GNU toolchain, install WinLibs MinGW-w64 (`winget install BrechtSanders.WinLibs.POSIX.UCRT`).

```powershell
git clone https://github.com/avinashdet-debug/cloudbridge.git
cd cloudbridge
cargo build --release
```

Double-click **`Start-CloudBridge-Hidden.vbs`** to launch silently (or run `target\release\cloudbridge.exe`).

---

## Browser Extension Setup

### Chrome / Edge / Brave / Opera / Vivaldi / Arc
1. Open `chrome://extensions` (or `edge://extensions`, `brave://extensions`, `opera://extensions`, `vivaldi://extensions`).
2. Turn **ON Developer mode** (top-right).
3. Click **Load unpacked** and select the **`extension`** folder inside your CloudBridge install directory (`%LOCALAPPDATA%\Programs\CloudBridge\extension` or this repo).

### Firefox / Zen / LibreWolf / Floorp
1. Open `about:debugging#/runtime/this-firefox`.
2. Click **Load Temporary Add-on…** and select **`extension-firefox\manifest.json`**.

---

## CLI Reference (Optional)

CloudBridge also ships a full CLI for automation, LAN sharing, and offline USB transfer:

```powershell
cloudbridge init                                          # Create default config.toml
cloudbridge bench                                         # Benchmark cloud & CDN endpoints
cloudbridge fetch <url> --concurrency 16                  # Parallel range download with resume
cloudbridge fetch <url> --sha256 <64-hex-digits>          # Check the publisher's SHA-256 before saving
cloudbridge pull <manifest_url_or_path> [--lan-peer URL]  # Pull verified zstd chunks (cache -> LAN -> cloud)
cloudbridge pack <file> --out <dir> --zstd-level 6        # Compress & split into SHA-256 chunks
cloudbridge unpack <manifest.json> --out <dir>            # Offline verify & reassemble from USB/folder
cloudbridge cache-index <dir>                             # Index local files for chunk deduplication
cloudbridge cache-stats                                   # View local chunk store statistics
cloudbridge serve-lan --bind 0.0.0.0:9090                 # Share cached chunks over local Wi-Fi/LAN
cloudbridge cloud-status                                  # Inspect project checks & releases
cloudbridge ui [--port 8787] [--no-open]                  # Start local desktop UI server
```

### Recovery in 0.9.5

HTTP range reuse requires a strong ETag or expected SHA-256. Without either, CloudBridge uses one stream and restarts from zero after an interruption. Supply a trusted publisher checksum whenever possible. A computed digest alone cannot confirm file identity.

The app saves jobs.json and jobs.json.bak together. Check the dashboard for storage warnings. If a write fails, the app retries while running. Keep it open and check free space and permissions. If neither file can be read, changes remain temporary. Exit the app, preserve both files and restore a valid queue before restarting.

### Measuring direct downloads

Build with `cargo build --release --locked`. On Windows, use Python 3.11 or later to run
`python tests/transfer_benchmark.py target/release/cloudbridge.exe --rounds 3`.
For a comparison, pass two executable paths before `--rounds`. The script alternates
their order, downloads 100 MB, 1 GB and 5 GB files from a local byte-range server,
and checks every byte with SHA-256. It needs about 6 GB of free temporary space.
Use `--sizes 100` for a shorter check.

Elapsed time includes CLI startup, transfer and finalization. The independent hash
check runs after the timer stops. Results measure local HTTP and disk performance.
Internet transfer speeds depend on the remote server and network.

Run `python tests/download_smoke.py` to exercise interrupted transfers, failed
workers, changing files, range validation and checksum mismatches.

---

## Security & Privacy
- Runs **100% locally** on `127.0.0.1:8787` — no telemetry, no analytics, no external accounts required.
- Strict CORS policy allows **only** `http://127.0.0.1`, `http://localhost`, and browser extension origins (`chrome-extension://`, `moz-extension://`).
- Session cookies and headers forwarded by extensions stay **strictly in memory** and are never written to `jobs.json`.
- LAN server validates chunk hashes strictly (64-char hex) and blocks directory traversal attempts on manifest routes.

---

## Contributing
Pull requests and issues are welcome at **[github.com/avinashdet-debug/cloudbridge](https://github.com/avinashdet-debug/cloudbridge)**.  
Please ensure `cargo check --release` passes with zero warnings and keep changes free of third-party trademarks.

## License
Released under the **[MIT License](LICENSE)** — Copyright © 2026 **Avinash V**.  
All code, UI, and assets are original open-source work. CloudBridge is an independent project and is not affiliated with any commercial download manager vendor.

