const API_BASE = "http://127.0.0.1:8787";

const statusPill = document.getElementById("statusPill");
const captureToggle = document.getElementById("captureToggle");
const videoOverlayToggle = document.getElementById("videoOverlayToggle");
const excludedDomains = document.getElementById("excludedDomains");
const minSizeMb = document.getElementById("minSizeMb");
const quickUrl = document.getElementById("quickUrl");
const dlBtn = document.getElementById("dlBtn");
const msg = document.getElementById("msg");
const jobsList = document.getElementById("jobsList");
const detectedCard = document.getElementById("detectedCard");
const detectedList = document.getElementById("detectedList");

chrome.storage.local.get(
  { autoCapture: true, videoOverlay: true, excludedDomains: "", minSizeMb: 0, lastCaptureError: "" },
  (data) => {
    captureToggle.checked = !!data.autoCapture;
    videoOverlayToggle.checked = data.videoOverlay !== false;
    excludedDomains.value = data.excludedDomains || "";
    minSizeMb.value = data.minSizeMb || 0;
    if (data.lastCaptureError) msg.textContent = data.lastCaptureError;
  }
);

captureToggle.addEventListener("change", () => {
  chrome.storage.local.set({ autoCapture: captureToggle.checked });
  msg.textContent = captureToggle.checked ? "Auto-capture enabled" : "Auto-capture paused";
});

videoOverlayToggle.addEventListener("change", () => {
  chrome.storage.local.set({ videoOverlay: videoOverlayToggle.checked });
  msg.textContent = videoOverlayToggle.checked ? "Floating video button ON" : "Floating video button OFF";
});

excludedDomains.addEventListener("change", () => {
  chrome.storage.local.set({ excludedDomains: excludedDomains.value.trim() });
  msg.textContent = "Domain filter saved";
});

minSizeMb.addEventListener("change", () => {
  const v = Math.max(0, parseFloat(minSizeMb.value || "0") || 0);
  chrome.storage.local.set({ minSizeMb: v });
  msg.textContent = v > 0 ? `Capturing files ≥ ${v} MB` : "Capturing all file sizes";
});

document.getElementById("openDash").addEventListener("click", async () => {
  try {
    await fetch(`${API_BASE}/api/open-app`, { method: "POST" });
    window.close();
  } catch {
    msg.textContent = "Start CloudBridge from Start Menu first!";
  }
});

dlBtn.addEventListener("click", async () => {
  const url = quickUrl.value.trim();
  if (!url) return;
  msg.textContent = "Sending with session headers…";
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  chrome.runtime.sendMessage(
    { type: "SEND_URL", url, referer: tab?.url || null },
    (resp) => {
      if (resp && resp.ok) {
        quickUrl.value = "";
        msg.textContent = "Started! Check dashboard for live speed.";
        refresh();
      } else {
        msg.textContent = "Start cloudbridge.exe first!";
      }
    }
  );
});

const fmtBytes = (b) => {
  if (!b) return "—";
  const u = ["B", "KB", "MB", "GB"];
  let i = 0, v = b;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return v.toFixed(i === 0 ? 0 : 1) + " " + u[i];
};

async function loadDetected() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (!tab) return;
  chrome.runtime.sendMessage({ type: "GET_DETECTED", tabId: tab.id }, (resp) => {
    const items = (resp && resp.items) || [];
    if (!items.length) {
      detectedCard.style.display = "none";
      return;
    }
    detectedCard.style.display = "block";
    detectedList.replaceChildren(...items.map((it, idx) => {
      const job = element("div", "job");
      const row = element("div", "job-row");
      const info = document.createElement("div");
      info.style.minWidth = "0";
      const label = it.type === "hls" ? "HLS Stream" : it.type === "dash"
        ? "DASH Stream" : String(it.type) + " · " + fmtBytes(it.size);
      info.append(element("div", "job-name", it.name), element("div", "muted", label));
      const button = element("button", "btn mini", "Get");
      button.dataset.idx = String(idx);
      row.append(info, button);
      job.append(row);
      return job;
    }));
    detectedList.querySelectorAll("button[data-idx]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const it = items[parseInt(btn.dataset.idx, 10)];
        chrome.runtime.sendMessage(
          { type: "SEND_URL", url: it.url, name: it.name, referer: tab.url || it.referer },
          (r) => {
            msg.textContent = r && r.ok ? `Sent ${it.name}!` : "Start cloudbridge.exe first!";
            refresh();
          }
        );
      });
    });
  });
}

async function refresh() {
  try {
    const hr = await fetch(`${API_BASE}/api/health`);
    if (!hr.ok) throw new Error("down");
    statusPill.textContent = "Connected";
    statusPill.classList.add("on");

    const jr = await fetch(`${API_BASE}/api/jobs`);
    const jd = await jr.json();
    const jobs = (jd.jobs || []).slice(0, 4);
    if (!jobs.length) {
      jobsList.innerHTML = '<div class="muted">No active transfers.</div>';
      return;
    }
    jobsList.replaceChildren(...jobs.map((j) => {
      const job = element("div", "job");
      const pct = Math.max(0, Math.min(100, Number(j.progress_pct) || 0));
      const speed = j.status === "running" ? " · " + (Number(j.speed_mbps) || 0).toFixed(1) + " Mbps" : "";
      const bar = element("div", "bar");
      const fill = document.createElement("div");
      fill.style.width = pct.toFixed(1) + "%";
      bar.append(fill);
      job.append(element("div", "job-name", j.file_name),
        element("div", "muted", j.status + " · " + pct.toFixed(0) + "%" + speed), bar);
      return job;
    }));
  } catch {
    statusPill.textContent = "Offline";
    statusPill.classList.remove("on");
    jobsList.innerHTML = '<div class="muted">Run cloudbridge.exe to connect.</div>';
  }
}

function element(tag, className, text = "") {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = text;
  return node;
}

loadDetected();
refresh();
setInterval(refresh, 1500);
