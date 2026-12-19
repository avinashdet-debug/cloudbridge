const API_BASE = "http://127.0.0.1:8787";
const MIN_SNIFF_BYTES = 2 * 1024 * 1024; // 2 MB threshold for badge detection
const DUPLICATE_WINDOW_MS = 15000;
const BLOCKED_HOSTS = [
  "youtube.com",
  "youtu.be",
  "googlevideo.com",
  "netflix.com",
  "primevideo.com",
  "disneyplus.com",
  "hotstar.com",
  "hulu.com",
  "max.com",
  "spotify.com",
];
const detectedByTab = new Map(); // tabId -> [{ url, name, size, type, referer }]
const recentCaptures = new Map(); // normalizedUrl -> timestamp

function isBlockedHost(url) {
  if (!url) return false;
  try {
    const host = new URL(url).hostname.toLowerCase();
    return BLOCKED_HOSTS.some((d) => host === d || host.endsWith("." + d));
  } catch {
    return false;
  }
}

function isHlsUrl(url) {
  if (!url) return false;
  const noQ = String(url).split(/[?#]/)[0].toLowerCase();
  return noQ.endsWith(".m3u8");
}

function guessHlsName(url) {
  const base = guessName(url);
  if (base.toLowerCase().endsWith(".m3u8")) {
    return `${base.slice(0, -5)}.mp4`;
  }
  return base.includes(".") ? base : `${base}.mp4`;
}

chrome.runtime.onInstalled.addListener(() => {
  chrome.storage.local.get({ autoCapture: true, videoOverlay: true }, (data) => {
    const patch = {};
    if (data.autoCapture === undefined) patch.autoCapture = true;
    if (data.videoOverlay === undefined) patch.videoOverlay = true;
    if (Object.keys(patch).length) chrome.storage.local.set(patch);
  });

  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "cloudbridge-download",
      title: "Download with CloudBridge (Fast)",
      contexts: ["link", "image", "video", "audio"],
    });
  });
});

function isCapturableUrl(url) {
  if (!url) return false;
  return url.startsWith("http://") || url.startsWith("https://");
}

function filenameFromPath(fullPath) {
  if (!fullPath) return null;
  const parts = fullPath.split(/[\\/]/);
  const last = parts[parts.length - 1];
  return last && last.trim() ? last.trim() : null;
}

function guessName(url) {
  try {
    const u = new URL(url);
    const last = u.pathname.split("/").pop();
    return last && last.includes(".") ? decodeURIComponent(last) : u.hostname;
  } catch {
    return "file";
  }
}

async function gatherSessionHeaders(url, refererHint) {
  const headers = {
    user_agent: self.navigator?.userAgent || null,
    referer: refererHint || null,
    cookie: null,
  };
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (cookies && cookies.length) {
      headers.cookie = cookies.map((c) => `${c.name}=${c.value}`).join("; ");
    }
  } catch {
    // Gracefully skip if cookies API is unavailable for this URL.
  }
  return headers;
}

function normalizeUrlKey(url) {
  try {
    const u = new URL(url);
    return `${u.origin}${u.pathname}`.toLowerCase();
  } catch {
    return String(url || "").split("?")[0].toLowerCase();
  }
}

function isRecentDuplicate(url) {
  const key = normalizeUrlKey(url);
  const now = Date.now();
  for (const [k, ts] of recentCaptures.entries()) {
    if (now - ts > DUPLICATE_WINDOW_MS) recentCaptures.delete(k);
  }
  if (recentCaptures.has(key)) return true;
  recentCaptures.set(key, now);
  return false;
}

async function sendToCloudBridge(url, outputName, refererHint) {
  const headers = await gatherSessionHeaders(url, refererHint);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 3000);
  try {
    const res = await fetch(`${API_BASE}/api/extension/add`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      signal: controller.signal,
      body: JSON.stringify({
        url,
        output_name: outputName || null,
        auto_tune: true,
        concurrency: 16,
        confirm: true,
        headers,
        source: "chrome",
      }),
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return await res.json();
  } finally {
    clearTimeout(timer);
  }
}

function notify(title, message) {
  chrome.notifications.create({
    type: "basic",
    iconUrl: "icons/icon128.png",
    title,
    message,
  });
}

function updateBadge(tabId) {
  const list = detectedByTab.get(tabId) || [];
  const text = list.length ? String(Math.min(list.length, 99)) : "";
  chrome.action.setBadgeText({ tabId, text }).catch(() => {});
  if (text) {
    chrome.action.setBadgeBackgroundColor({ tabId, color: "#0ea5e9" }).catch(() => {});
  }
}

// Read-only header sniffer for downloadable media/archives/large files (>= 2 MB)
chrome.webRequest.onHeadersReceived.addListener(
  (details) => {
    if (details.tabId < 0 || !isCapturableUrl(details.url)) return;
    if (details.url.startsWith(API_BASE)) return;
    const initiatorUrl = details.initiator || details.originUrl || null;
    if (isBlockedHost(details.url) || isBlockedHost(initiatorUrl)) return;
    const headers = details.responseHeaders || [];
    let ct = "";
    let len = 0;
    let disp = "";
    for (const h of headers) {
      const k = (h.name || "").toLowerCase();
      if (k === "content-type") ct = (h.value || "").toLowerCase();
      else if (k === "content-length") len = parseInt(h.value || "0", 10) || 0;
      else if (k === "content-disposition") disp = (h.value || "").toLowerCase();
    }
    const isHls = isHlsUrl(details.url);
    const isMedia = ct.startsWith("video/") || ct.startsWith("audio/");
    const isDownload =
      disp.includes("attachment") ||
      ct.includes("application/octet-stream") ||
      ct.includes("application/zip") ||
      ct.includes("application/x-7z") ||
      ct.includes("application/x-rar") ||
      ct.includes("application/pdf");

    if (isHls || (isMedia && len >= 512 * 1024) || (isDownload && len >= MIN_SNIFF_BYTES)) {
      const list = detectedByTab.get(details.tabId) || [];
      if (!list.some((x) => x.url === details.url)) {
        const entry = {
          url: details.url,
          name: isHls ? guessHlsName(details.url) : guessName(details.url),
          size: isHls ? 0 : len,
          type: isHls ? "hls" : isMedia ? "media" : "file",
          referer: initiatorUrl,
        };
        list.unshift(entry);
        if (list.length > 10) list.pop();
        detectedByTab.set(details.tabId, list);
        updateBadge(details.tabId);
      }
    }
  },
  { urls: ["<all_urls>"] },
  ["responseHeaders"]
);

chrome.tabs.onRemoved.addListener((tabId) => {
  detectedByTab.delete(tabId);
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.status === "loading") {
    detectedByTab.delete(tabId);
    updateBadge(tabId);
  }
});

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg && msg.type === "GET_DETECTED") {
    const tabId = msg.tabId ?? sender?.tab?.id;
    sendResponse({ items: (tabId >= 0 && detectedByTab.get(tabId)) || [] });
    return true;
  }
  if (msg && msg.type === "GET_BEST_HLS") {
    const tabId = msg.tabId ?? sender?.tab?.id;
    const pageUrl = sender?.tab?.url || msg.pageUrl || "";
    if (tabId < 0 || isBlockedHost(pageUrl)) {
      sendResponse({ item: null });
      return true;
    }
    const items = detectedByTab.get(tabId) || [];
    const hlsItems = items.filter((x) => x.type === "hls" && !isBlockedHost(x.url));
    // Prefer master/index playlists over segment-only variants if multiple detected.
    const best =
      hlsItems.find((x) => /master|playlist|index/i.test(x.url)) || hlsItems[0] || null;
    sendResponse({ item: best });
    return true;
  }
  if (msg && msg.type === "SEND_URL") {
    if (isHlsUrl(msg.url) && isBlockedHost(msg.url)) {
      sendResponse({ ok: false, error: "Excluded domain" });
      return true;
    }
    sendToCloudBridge(msg.url, msg.name || null, msg.referer || null)
      .then((res) => sendResponse({ ok: true, res }))
      .catch((err) => sendResponse({ ok: false, error: err.message }));
    return true;
  }
});

// Right-click menu handler with session headers
chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== "cloudbridge-download") return;
  const url = info.linkUrl || info.srcUrl;
  if (!isCapturableUrl(url)) return;
  if (isHlsUrl(url) && isBlockedHost(url)) {
    notify("Excluded Domain", "This site is excluded from CloudBridge HLS downloads.");
    return;
  }
  try {
    await sendToCloudBridge(url, null, info.pageUrl || tab?.url || null);
    notify("Sent to CloudBridge", "Accelerating with adaptive auto-tuning.");
  } catch {
    notify("CloudBridge Offline", "Start cloudbridge.exe first, then try again.");
  }
});

function isDomainExcluded(url, excludedRaw) {
  if (!excludedRaw || !excludedRaw.trim()) return false;
  let host = "";
  try {
    host = new URL(url).hostname.toLowerCase();
  } catch {
    return false;
  }
  const domains = excludedRaw
    .split(/[\s,;]+/)
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
  return domains.some((d) => host === d || host.endsWith("." + d));
}

// Intercept browser downloads automatically with session headers when enabled.
// Pauses Chrome's transfer immediately so it doesn't race ahead while forwarding.
chrome.downloads.onCreated.addListener((item) => {
  const url = item.finalUrl || item.url;
  if (!isCapturableUrl(url)) return;

  chrome.storage.local.get(
    { autoCapture: true, excludedDomains: "", minSizeMb: 0 },
    async (data) => {
      if (!data.autoCapture) return;
      if (isDomainExcluded(url, data.excludedDomains)) return;
      const minBytes = Math.max(0, parseFloat(data.minSizeMb || "0") || 0) * 1024 * 1024;
      if (minBytes > 0 && item.totalBytes > 0 && item.totalBytes < minBytes) return;

      chrome.downloads.pause(item.id, () => {
        void chrome.runtime.lastError;
      });

      // Skip rapid duplicate triggers for the exact same file.
      if (isRecentDuplicate(url)) {
        chrome.downloads.cancel(item.id, () => {
          void chrome.runtime.lastError;
          chrome.downloads.erase({ id: item.id }, () => {
            void chrome.runtime.lastError;
          });
        });
        notify("Duplicate Skipped", "Already sent to CloudBridge.");
        return;
      }

      try {
        const name = filenameFromPath(item.filename);
        const out = await sendToCloudBridge(url, name, item.referrer || null);
        if (out && out.ok) {
          chrome.downloads.cancel(item.id, () => {
            void chrome.runtime.lastError;
            chrome.downloads.erase({ id: item.id }, () => {
              void chrome.runtime.lastError;
            });
          });
          if (out.pending) {
            // Native Download File Info window is now open — no noisy banner needed.
          } else if (out.duplicate) {
            notify("Already in CloudBridge", out.message || "Skipped duplicate download.");
          } else {
            notify(
              "Captured by CloudBridge",
              name ? `Downloading ${name} fast!` : "Downloading with adaptive acceleration!"
            );
          }
        } else {
          chrome.downloads.resume(item.id, () => {
            void chrome.runtime.lastError;
          });
        }
      } catch {
        // CloudBridge isn't running — resume browser download cleanly.
        chrome.downloads.resume(item.id, () => {
          void chrome.runtime.lastError;
        });
      }
    }
  );
});
