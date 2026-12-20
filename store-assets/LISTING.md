# Browser Store Publishing Guide (Auto-Prompt & Auto-Updates)

Publishing CloudBridge's bundled extension to the official browser stores removes manual `Developer mode -> Load unpacked` steps forever: browsers prompt users to enable it automatically and silently push updates.

## Packages to Upload
Build both store packages with:
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File installer\Build-Extension-Packages.ps1
```
- **Chrome Web Store** (one-time $5 developer fee) & **Microsoft Edge Add-ons** (free): `dist\cloudbridge-chromium-v0.9.1.zip`
- **Firefox Add-ons / AMO** (free): `dist\cloudbridge-firefox-v0.9.1.xpi`

## Copy-Paste Listing Metadata
- **Name:** `CloudBridge Downloader`
- **Summary (≤132 chars):** `Open-source browser capture, multi-thread acceleration, non-DRM HLS/DASH video button, magnet capture & Site Grabber for CloudBridge.`
- **Category:** Productivity / Tools
- **Homepage / Support URL:** `https://github.com/avinashdet-debug/cloudbridge`
- **Privacy Policy:** Runs 100% locally against `http://127.0.0.1:8787`. No analytics, no telemetry, no third-party servers. Session cookies/headers forwarded to the local desktop app stay strictly in RAM and are never written to disk.

## Permission Justifications (for Store Review)
- `downloads`: Intercepts browser downloads to forward them to the local CloudBridge desktop app (`127.0.0.1:8787`) and cancels/resumes based on user choice.
- `contextMenus`: Adds right-click "Download with CloudBridge (Fast)" and "Grab All Page Links (CloudBridge)".
- `storage`: Persists user toggles (`autoCapture`, `videoOverlay`, `excludedDomains`, `minSizeMb`, `lastCaptureError`).
- `notifications`: Displays capture/duplicate/offline status notifications.
- `cookies`: Forwards session cookies exclusively to `http://127.0.0.1:8787` (kept strictly in RAM) so authenticated downloads work.
- `tabs`: Identifies the active tab when displaying detected files/streams in the extension popup.
- `webRequest`: Read-only inspection of response headers (`Content-Type`, `Content-Length`, `Content-Disposition`) to detect downloadable files and non-DRM `.m3u8`/`.mpd` streams.
- `<all_urls>`: Needed for content-script download button over direct/HLS/DASH `<video>` tags, `Alt`/`Shift` hold-key overrides, and `magnet:` click interception across user-visited websites (YouTube & DRM streaming services excluded).

## Enabling Automatic Browser Prompts in Windows Installer
After store approval:
1. Copy the approved **Chrome Extension ID** into `#define ChromeStoreExtId "..."` in `installer/CloudBridge.iss`.
2. Copy the approved **Edge Extension ID** into `#define EdgeStoreExtId "..."` in `installer/CloudBridge.iss`.
3. Rebuild `CloudBridge-Setup-vX.Y.Z.exe` — Inno Setup automatically registers the official documented `HKCU\Software\...\Extensions\<id>` `update_url` keys.
