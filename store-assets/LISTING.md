# Browser Store Publishing Guide

Prepare unpacked extensions for review. Each browser store requires a publisher account and review.
The unsigned Firefox ZIP is for submission to Mozilla.

## Packages to Upload
Build both store packages with:
```powershell
 .\installer\Build-Extension-Packages.ps1
```
- **Chrome Web Store** & **Microsoft Edge Add-ons**: `dist\cloudbridge-chromium-v0.9.5.zip`
- **Firefox Add-ons / AMO**: `dist\cloudbridge-firefox-v0.9.5.zip`

## Copy-Paste Listing Metadata
- **Name:** `CloudBridge Downloader`
- **Summary (≤132 chars):** `Open-source browser capture, multi-thread acceleration, non-DRM HLS/DASH video button, magnet capture & Site Grabber for CloudBridge.`
- **Category:** Productivity / Tools
- **Homepage / Support URL:** `https://github.com/avinashdet-debug/cloudbridge`
- **Privacy Policy:** https://github.com/avinashdet-debug/cloudbridge/blob/main/store-assets/PRIVACY.md

## Permission Justifications (for Store Review)
- `downloads`: Intercepts browser downloads to forward them to the local CloudBridge desktop app (`127.0.0.1:8787`) and cancels/resumes based on user choice.
- `contextMenus`: Adds right-click "Download with CloudBridge (Fast)" and "Grab All Page Links (CloudBridge)".
- `storage`: Persists user toggles (`autoCapture`, `videoOverlay`, `excludedDomains`, `minSizeMb`, `lastCaptureError`).
- `notifications`: Displays capture/duplicate/offline status notifications.
- `cookies`: Forwards session cookies exclusively to `http://127.0.0.1:8787` (kept strictly in RAM) so authenticated downloads work.
- `tabs`: Identifies the active tab when displaying detected files/streams in the extension popup.
- `webRequest`: Read-only inspection of response headers (`Content-Type`, `Content-Length`, `Content-Disposition`) to detect downloadable files and non-DRM `.m3u8`/`.mpd` streams.
- `<all_urls>`: Needed for content-script download button over direct/HLS/DASH `<video>` tags, `Alt`/`Shift` hold-key overrides, and `magnet:` click interception across user-visited websites (YouTube & DRM streaming services excluded).

## Distribution checks

These archives are for review. Confirm the published privacy link, permission disclosures and store approval before distributing. Test installation, updates, capture and removal in a clean browser profile. The current Windows setup checks the connection and provides manual loading instructions. Users must approve installation.
