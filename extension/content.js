(() => {
  if (location.href === "http://127.0.0.1:8787/chrome-setup" && window === window.top) {
    chrome.runtime.sendMessage({type: "CLOUDBRIDGE_SETUP"}, reply => {
      if (chrome.runtime.lastError || !reply) return;
      document.dispatchEvent(new CustomEvent("cloudbridge-ready", {detail: JSON.stringify(reply)}));
    });
    return;
  }
  if (window.__cloudbridgeVideoOverlayLoaded) return;
  window.__cloudbridgeVideoOverlayLoaded = true;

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

  function isBlockedPage() {
    try {
      const host = location.hostname.toLowerCase();
      return BLOCKED_HOSTS.some((d) => host === d || host.endsWith("." + d));
    } catch {
      return false;
    }
  }

  if (isBlockedPage()) return;

  let enabled = true;
  let autoCapture = true;
  let dismissedForPage = false;
  let currentVideo = null;
  let hideTimer = null;
  let hostEl = null;
  let btnEl = null;
  let labelEl = null;
  let tabHlsItem = null;
  let lastHlsCheckMs = 0;

  function refreshBestHls() {
    const now = Date.now();
    if (now - lastHlsCheckMs < 1500) return;
    lastHlsCheckMs = now;
    try {
      chrome.runtime.sendMessage(
        { type: "GET_BEST_STREAM", pageUrl: location.href },
        (resp) => {
          if (chrome.runtime.lastError) return;
          tabHlsItem = resp && resp.item ? resp.item : null;
        }
      );
    } catch {}
  }

  refreshBestHls();

  chrome.storage?.local?.get({ videoOverlay: true, autoCapture: true }, (data) => {
    enabled = data.videoOverlay !== false;
    autoCapture = data.autoCapture !== false;
    if (!enabled) hideOverlay();
  });

  chrome.storage?.onChanged?.addListener((changes, area) => {
    if (area === "local") {
      if (changes.videoOverlay) {
        enabled = changes.videoOverlay.newValue !== false;
        if (!enabled) hideOverlay();
      }
      if (changes.autoCapture) {
        autoCapture = changes.autoCapture.newValue !== false;
      }
    }
  });

  function isDirectHttpUrl(url) {
    if (!url || typeof url !== "string") return false;
    return url.startsWith("http://") || url.startsWith("https://");
  }

  function resolveDirectVideoUrl(video) {
    if (!video) return null;
    if (isDirectHttpUrl(video.currentSrc)) return video.currentSrc;
    if (isDirectHttpUrl(video.src)) return video.src;
    const sources = video.querySelectorAll("source[src]");
    for (const s of sources) {
      const candidate = s.getAttribute("src");
      if (!candidate) continue;
      try {
        const abs = new URL(candidate, location.href).href;
        if (isDirectHttpUrl(abs)) return abs;
      } catch {}
    }
    return null;
  }

  function isEligibleVideo(video) {
    if (!video || !video.isConnected) return false;
    const rect = video.getBoundingClientRect();
    if (rect.width < 200 || rect.height < 120) return false;
    // Skip silent looping background wallpaper videos unless user has controls.
    if (video.muted && video.loop && !video.controls) return false;
    return Boolean(resolveDirectVideoUrl(video) || (tabHlsItem && tabHlsItem.url));
  }

  function resolveDownloadTarget(video) {
    const direct = resolveDirectVideoUrl(video);
    if (direct) return { url: direct, name: guessFileName(direct) };
    if (tabHlsItem && tabHlsItem.url) {
      const baseTitle = (document.title || "video")
        .replace(/[<>:"/\\|?*]+/g, "_")
        .trim()
        .slice(0, 60);
      const rawName = tabHlsItem.name || "";
      const genericStream = /^(master|playlist|index|manifest|stream|chunklist)\.(mp4|ts|m3u8|mpd)$/i.test(rawName);
      const name = !rawName || genericStream ? `${baseTitle || "video"}.mp4` : rawName;
      return { url: tabHlsItem.url, name };
    }
    return null;
  }

  function guessFileName(url) {
    try {
      const u = new URL(url);
      const last = decodeURIComponent(u.pathname.split("/").pop() || "");
      if (last && last.includes(".")) return last;
      const base = (document.title || "video")
        .replace(/[<>:"/\\|?*]+/g, "_")
        .trim()
        .slice(0, 60);
      return `${base || "video"}.mp4`;
    } catch {
      return "video.mp4";
    }
  }

  function ensureOverlay() {
    if (hostEl) return;
    hostEl = document.createElement("div");
    hostEl.id = "__cloudbridge_vid_host";
    hostEl.style.cssText =
      "position:fixed;z-index:2147483647;display:none;pointer-events:auto;top:0;left:0;";
    const shadow = hostEl.attachShadow({ mode: "closed" });

    const style = document.createElement("style");
    style.textContent = `
      .wrap {
        display: inline-flex;
        align-items: center;
        gap: 2px;
        background: rgba(9, 14, 26, 0.92);
        border: 1px solid rgba(56, 189, 248, 0.55);
        border-radius: 999px;
        padding: 3px 4px 3px 6px;
        box-shadow: 0 8px 24px rgba(0, 0, 0, 0.45);
        backdrop-filter: blur(8px);
        font-family: "Segoe UI", system-ui, -apple-system, sans-serif;
        user-select: none;
        transition: transform 0.14s ease, border-color 0.14s ease, opacity 0.14s ease;
      }
      .wrap:hover { border-color: #38bdf8; transform: translateY(-1px); }
      button.dl {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        border: 0;
        background: linear-gradient(135deg, #38bdf8, #3b82f6);
        color: #03101d;
        font: 700 11.5px/1 "Segoe UI", system-ui, sans-serif;
        padding: 6px 10px;
        border-radius: 999px;
        cursor: pointer;
        white-space: nowrap;
      }
      button.dl.sent {
        background: linear-gradient(135deg, #10b981, #34d399);
      }
      button.dl.err {
        background: linear-gradient(135deg, #f43f5e, #fb7185);
        color: #fff;
      }
      button.close {
        border: 0;
        background: transparent;
        color: #94a3b8;
        font: 600 13px/1 "Segoe UI", system-ui, sans-serif;
        padding: 4px 6px;
        border-radius: 999px;
        cursor: pointer;
      }
      button.close:hover { color: #f1f5f9; background: rgba(148, 163, 184, 0.2); }
      svg { width: 12px; height: 12px; flex-shrink: 0; }
    `;

    const wrap = document.createElement("div");
    wrap.className = "wrap";

    btnEl = document.createElement("button");
    btnEl.className = "dl";
    btnEl.title = "Download this video with CloudBridge (multi-thread)";
    btnEl.innerHTML =
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12"/><path d="m7 10 5 5 5-5"/><path d="M5 19h14"/></svg>';
    labelEl = document.createElement("span");
    labelEl.textContent = "CloudBridge";
    btnEl.appendChild(labelEl);

    const closeBtn = document.createElement("button");
    closeBtn.className = "close";
    closeBtn.title = "Hide floating button on this page";
    closeBtn.textContent = "×";

    wrap.appendChild(btnEl);
    wrap.appendChild(closeBtn);
    shadow.appendChild(style);
    shadow.appendChild(wrap);
    document.documentElement.appendChild(hostEl);

    wrap.addEventListener("mouseenter", () => {
      if (hideTimer) clearTimeout(hideTimer);
    });
    wrap.addEventListener("mouseleave", () => {
      scheduleHide();
    });

    closeBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      dismissedForPage = true;
      hideOverlay();
    });

    btnEl.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      const target = resolveDownloadTarget(currentVideo);
      if (!target) return;
      const { url, name } = target;
      btnEl.className = "dl";
      labelEl.textContent = "Sending…";
      chrome.runtime.sendMessage(
        { type: "SEND_URL", url, name, referer: location.href },
        (resp) => {
          if (chrome.runtime.lastError || !resp || !resp.ok) {
            btnEl.className = "dl err";
            labelEl.textContent = "App Offline";
          } else {
            btnEl.className = "dl sent";
            labelEl.textContent = "Sent!";
          }
          setTimeout(() => {
            if (btnEl && labelEl) {
              btnEl.className = "dl";
              labelEl.textContent = "CloudBridge";
            }
          }, 2200);
        }
      );
    });
  }

  function positionFor(video) {
    if (!hostEl || !video || !video.isConnected) return hideOverlay();
    const rect = video.getBoundingClientRect();
    if (rect.width < 200 || rect.height < 120 || rect.bottom < 0 || rect.top > window.innerHeight) {
      return hideOverlay();
    }
    const top = Math.max(8, Math.min(window.innerHeight - 44, rect.top + 10));
    const rightGap = Math.max(8, rect.right - 148);
    hostEl.style.top = `${Math.round(top)}px`;
    hostEl.style.left = `${Math.round(Math.max(8, rightGap))}px`;
    hostEl.style.display = "block";
  }

  function showFor(video) {
    if (!enabled || dismissedForPage) return;
    if (!isEligibleVideo(video)) return;
    if (hideTimer) clearTimeout(hideTimer);
    currentVideo = video;
    ensureOverlay();
    positionFor(video);
  }

  function scheduleHide() {
    if (hideTimer) clearTimeout(hideTimer);
    hideTimer = setTimeout(() => {
      hideOverlay();
    }, 350);
  }

  function hideOverlay() {
    if (hostEl) hostEl.style.display = "none";
    currentVideo = null;
  }

  // Detect video under cursor even when overlays intercept pointer events.
  document.addEventListener(
    "mousemove",
    (e) => {
      if (!enabled || dismissedForPage) return;
      const videos = document.querySelectorAll("video");
      if (videos.length && !tabHlsItem) refreshBestHls();
      for (const v of videos) {
        if (!isEligibleVideo(v)) continue;
        const r = v.getBoundingClientRect();
        if (
          e.clientX >= r.left &&
          e.clientX <= r.right &&
          e.clientY >= r.top &&
          e.clientY <= r.bottom
        ) {
          showFor(v);
          return;
        }
      }
      if (currentVideo && hostEl && hostEl.style.display === "block") {
        const hr = hostEl.getBoundingClientRect();
        const overBtn =
          e.clientX >= hr.left &&
          e.clientX <= hr.right &&
          e.clientY >= hr.top &&
          e.clientY <= hr.bottom;
        if (!overBtn) scheduleHide();
      }
    },
    { passive: true }
  );

  window.addEventListener(
    "scroll",
    () => {
      if (currentVideo && hostEl && hostEl.style.display === "block") {
        positionFor(currentVideo);
      }
    },
    { passive: true }
  );

  window.addEventListener(
    "resize",
    () => {
      if (currentVideo && hostEl && hostEl.style.display === "block") {
        positionFor(currentVideo);
      }
    },
    { passive: true }
  );

  function guessMagnetName(uri) {
    const m = /[?&]dn=([^&]+)/i.exec(String(uri || ""));
    if (m && m[1]) {
      try {
        return decodeURIComponent(m[1].replace(/\+/g, " "));
      } catch {
        return m[1];
      }
    }
    return "torrent-download";
  }

  // Hold-key overrides + magnet: link capture (Chrome never fires downloads.onCreated for protocol links).
  // - Hold Alt + click: bypass CloudBridge for that single click (uses browser downloader).
  // - Hold Shift + click on a file/stream link: force CloudBridge capture even below minSizeMb.
  document.addEventListener(
    "click",
    (e) => {
      if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey) return;
      const anchor = e.target && e.target.closest ? e.target.closest("a[href]") : null;
      if (!anchor) return;
      const rawHref = (anchor.getAttribute("href") || "").trim();
      if (!rawHref) return;

      if (e.altKey) {
        try {
          chrome.runtime.sendMessage({ type: "SET_BYPASS" }, () => void chrome.runtime.lastError);
        } catch {}
        return;
      }

      if (rawHref.toLowerCase().startsWith("magnet:?")) {
        if (!autoCapture) return;
        e.preventDefault();
        e.stopPropagation();
        try {
          chrome.runtime.sendMessage(
            { type: "SEND_URL", url: rawHref, name: guessMagnetName(rawHref), referer: location.href },
            (resp) => {
              if (chrome.runtime.lastError || !resp || !resp.ok) {
                console.warn("[CloudBridge] magnet capture failed:", chrome.runtime.lastError?.message || resp?.error);
              }
            }
          );
        } catch {}
        return;
      }

      if (e.shiftKey) {
        let abs = "";
        try {
          abs = new URL(rawHref, location.href).href;
        } catch {
          return;
        }
        if (!abs.startsWith("http://") && !abs.startsWith("https://") && !abs.startsWith("ftp://")) return;
        e.preventDefault();
        e.stopPropagation();
        try {
          chrome.runtime.sendMessage(
            { type: "SEND_URL", url: abs, name: guessFileName(abs), referer: location.href },
            () => void chrome.runtime.lastError
          );
        } catch {}
      }
    },
    true
  );
})();
