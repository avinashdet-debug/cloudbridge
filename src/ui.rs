use crate::cache::ChunkCache;
use crate::cloud::{
    bench_endpoints, list_github_releases, list_github_runs, submit_github_job, CloudJobRequest,
};
use crate::config::AppConfig;
use crate::downloader::{
    build_http_client_with_proxy, classify_category, download_direct, probe_remote, pull_manifest,
    DownloadOptions, ProgressHandle, RequestHeaders, SegmentSnapshot, SpeedLimiter,
    CANCELLED_SENTINEL, PAUSED_SENTINEL,
};
use crate::manifest::{percent_decode, sanitize_filename, sha256_file, write_atomic};
use anyhow::Result;
use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

#[derive(Clone)]
struct UiState {
    cfg: Arc<RwLock<AppConfig>>,
    cfg_path: PathBuf,
    cache: ChunkCache,
    client: Arc<RwLock<Client>>,
    limiter: Arc<SpeedLimiter>,
    jobs: Arc<RwLock<Vec<TrackedJob>>>,
    handles: Arc<RwLock<HashMap<String, ProgressHandle>>>,
    /// Session headers kept strictly in memory (never written to jobs.json on disk).
    session_headers: Arc<RwLock<HashMap<String, RequestHeaders>>>,
    /// Credential-bearing URLs (e.g. ftp://user:pass@) kept strictly in memory.
    secret_urls: Arc<RwLock<HashMap<String, String>>>,
    /// Optional per-job speed limiters (0.0 Mbps = follow global limiter only).
    per_job_limiters: Arc<RwLock<HashMap<String, Arc<SpeedLimiter>>>>,
    /// Temporary download confirmation dialogs waiting for user "Start Download".
    pending: Arc<RwLock<HashMap<String, PendingDownload>>>,
    /// Domain speed memory (hostnames + proven thread counts only).
    host_profiles: Arc<RwLock<crate::profiles::HostProfileStore>>,
    /// Latency-aware smart Auto-QoS controller.
    qos: Arc<RwLock<crate::qos::QosController>>,
    port: u16,
}

async fn http_client(state: &UiState) -> Client {
    state.client.read().await.clone()
}

#[derive(Debug, Clone)]
struct PendingDownload {
    id: String,
    url: String,
    file_name: String,
    has_explicit_name: bool,
    concurrency: usize,
    auto_tune: bool,
    headers: RequestHeaders,
    source: String,
    created_at: std::time::Instant,
}

#[derive(Debug, Deserialize)]
struct PendingStartReq {
    file_name: Option<String>,
    concurrency: Option<usize>,
    auto_tune: Option<bool>,
    scheduled: Option<bool>,
    open_app: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackedJob {
    pub id: String,
    pub kind: String, // "direct" | "manifest"
    pub file_name: String,
    pub category: String,
    pub target: String,
    #[serde(default)]
    pub mirrors: Vec<String>,
    pub save_path: String,
    pub status: String, // "running" | "paused" | "scheduled" | "completed" | "failed" | "cancelled"
    pub progress_pct: f64,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub speed_mbps: f64,
    pub eta_secs: Option<u64>,
    pub chunks_done: usize,
    pub chunks_total: usize,
    pub concurrency: usize,
    #[serde(default)]
    pub auto_tune: bool,
    #[serde(default)]
    pub tuning_note: String,
    #[serde(default = "default_priority")]
    pub priority: String, // "high" | "normal" | "low"
    #[serde(default = "default_scan_status")]
    pub scan_status: String, // "none" | "clean" | "threat" | "skipped"
    #[serde(default)]
    pub speed_limit_mbps: f64,
    pub resumable: bool,
    pub source: String, // "app" | "chrome" | "cloud"
    pub lan_peer: Option<String>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default = "default_hash_status")]
    pub hash_status: String, // "none" | "verified" | "mismatch" | "computed" | "skipped"
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub segments: Vec<SegmentSnapshot>,
    pub message: String,
    pub created_at: String,
}

fn default_hash_status() -> String {
    "none".to_string()
}

fn default_priority() -> String {
    "normal".to_string()
}

fn default_scan_status() -> String {
    "none".to_string()
}

#[derive(Debug, Deserialize)]
struct ProbeReq {
    url: String,
    #[serde(default)]
    headers: Option<RequestHeaders>,
}

#[derive(Debug, Deserialize)]
struct DirectFetchReq {
    url: String,
    output_name: Option<String>,
    concurrency: Option<usize>,
    auto_tune: Option<bool>,
    #[serde(default)]
    mirrors: Vec<String>,
    expected_sha256: Option<String>,
    headers: Option<RequestHeaders>,
    scheduled: Option<bool>,
    #[serde(default)]
    confirm: Option<bool>,
    #[serde(default)]
    speed_limit_mbps: Option<f64>,
    source: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JobLimitReq {
    speed_limit_mbps: f64,
}

#[derive(Debug, Deserialize)]
struct JobPriorityReq {
    priority: String, // "high" | "normal" | "low"
}

#[derive(Debug, Deserialize)]
struct JobConvertReq {
    format: String, // "mp4" | "mp3" | "m4a"
}

#[derive(Debug, Deserialize)]
struct GrabPageReq {
    url: String,
    #[serde(default)]
    ext_filter: Option<String>,
    #[serde(default)]
    crawl_depth: Option<u8>, // 1 (default) or 2 (same-origin subpages)
}

#[derive(Debug, Deserialize)]
struct PullManifestReq {
    manifest: String,
    lan_peer: Option<String>,
    concurrency: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct CloudSubmitReq {
    source_url: String,
    output_name: Option<String>,
    chunk_size_mb: Option<u32>,
    zstd_level: Option<i32>,
    extract_subpath: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SettingsUpdateReq {
    concurrency: Option<usize>,
    auto_concurrency: Option<bool>,
    auto_qos: Option<bool>,
    tail_hedging: Option<bool>,
    clipboard_watch: Option<bool>,
    speed_limit_mbps: Option<f64>,
    auto_resume_online: Option<bool>,
    schedule_enabled: Option<bool>,
    schedule_start: Option<String>,
    schedule_end: Option<String>,
    download_dir: Option<String>,
    max_active_downloads: Option<usize>,
    category_folders: Option<bool>,
    notify_sound: Option<bool>,
    auto_extract: Option<bool>,
    auto_remux_mp4: Option<bool>,
    auto_scan_av: Option<bool>,
    av_scanner_path: Option<String>,
    proxy_url: Option<String>,
    on_conflict: Option<String>,
    on_complete_action: Option<String>,
    remote_enabled: Option<bool>,
    remote_regenerate_pin: Option<bool>,
    github_repo: Option<String>,
    r2_public_url: Option<String>,
    oracle_peer_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BatchFetchReq {
    urls: Vec<String>,
    concurrency: Option<usize>,
    auto_tune: Option<bool>,
    scheduled: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct GrabLinksReq {
    text: String,
}

#[derive(Debug, Deserialize)]
struct MetalinkReq {
    /// Either an HTTP(S) URL to a .meta4/.metalink file or raw XML content.
    source: String,
    concurrency: Option<usize>,
    auto_tune: Option<bool>,
    scheduled: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct UpdateUrlReq {
    url: String,
    #[serde(default)]
    resume: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct DeleteJobQuery {
    #[serde(default)]
    delete_file: bool,
}

#[derive(Debug, Deserialize, Default)]
struct ClearCompletedReq {
    #[serde(default)]
    delete_files: bool,
}

#[derive(Debug, Deserialize)]
struct BulkJobsReq {
    action: String, // "pause" | "resume" | "delete"
    ids: Vec<String>,
    #[serde(default)]
    delete_files: bool,
}

#[derive(Debug, Deserialize)]
struct VerifyReq {
    expected_sha256: Option<String>,
}

pub async fn serve_ui(
    cfg: AppConfig,
    cache: ChunkCache,
    port: u16,
    open_browser: bool,
) -> Result<()> {
    cache.ensure_dirs()?;
    let cfg_path = AppConfig::default_config_path();
    let jobs_path = cfg.jobs_state_path();
    let initial_jobs = load_persisted_jobs(&jobs_path);
    let limiter = SpeedLimiter::new(cfg.speed_limit_mbps);

    let initial_client = build_http_client_with_proxy(Some(&cfg.proxy_url))
        .or_else(|_| build_http_client_with_proxy(None))?;
    let profiles_path = crate::profiles::HostProfileStore::default_path(&cfg.cache_dir);
    let initial_profiles = crate::profiles::HostProfileStore::load(&profiles_path);
    let state = UiState {
        cfg: Arc::new(RwLock::new(cfg)),
        cfg_path,
        cache,
        client: Arc::new(RwLock::new(initial_client)),
        limiter,
        jobs: Arc::new(RwLock::new(initial_jobs)),
        handles: Arc::new(RwLock::new(HashMap::new())),
        session_headers: Arc::new(RwLock::new(HashMap::new())),
        secret_urls: Arc::new(RwLock::new(HashMap::new())),
        per_job_limiters: Arc::new(RwLock::new(HashMap::new())),
        pending: Arc::new(RwLock::new(HashMap::new())),
        host_profiles: Arc::new(RwLock::new(initial_profiles)),
        qos: Arc::new(RwLock::new(crate::qos::QosController::default())),
        port,
    };

    // Background scheduler + Wi-Fi reconnect auto-resume loop.
    spawn_scheduler_and_resume_watcher(state.clone());

    // Opt-in Windows clipboard URL watcher (0% CPU when disabled or unchanged).
    spawn_clipboard_watcher(state.clone());

    // Optional PIN-protected phone remote control listener on port + 1 (0.0.0.0).
    let remote_state = state.clone();
    let remote_port = port.saturating_add(1);
    tokio::spawn(async move {
        let app = Router::new()
            .route("/", get(remote_html))
            .route("/remote", get(remote_html))
            .route("/api/jobs", get(api_jobs))
            .route("/api/fetch", post(api_fetch))
            .route("/api/jobs/pause-all", post(api_jobs_pause_all))
            .route("/api/jobs/resume-all", post(api_jobs_resume_all))
            .route("/api/jobs/{id}/pause", post(api_job_pause))
            .route("/api/jobs/{id}/resume", post(api_job_resume))
            .layer(middleware::from_fn_with_state(
                remote_state.clone(),
                remote_auth_middleware,
            ))
            .with_state(remote_state);
        if let Ok(listener) = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], remote_port))).await {
            let _ = axum::serve(listener, app).await;
        }
    });

    let app = Router::new()
        .route("/", get(index_html))
        .route("/confirm", get(confirm_html))
        .route("/remote", get(remote_html))
        .route("/api/health", get(api_health))
        .route("/api/status", get(api_status))
        .route("/api/settings", get(api_settings_get).post(api_settings_set))
        .route("/api/probe", post(api_probe))
        .route("/api/bench", post(api_bench))
        .route("/api/profiles", get(api_profiles))
        .route("/api/install-ffmpeg", post(api_install_ffmpeg))
        .route("/api/check-update", get(api_check_update))
        .route("/api/apply-update", post(api_apply_update))
        .route("/api/grab-links", post(api_grab_links))
        .route("/api/grab-page", post(api_grab_page))
        .route("/api/fetch", post(api_fetch))
        .route("/api/fetch/batch", post(api_fetch_batch))
        .route("/api/fetch/metalink", post(api_fetch_metalink))
        .route("/api/extension/add", post(api_extension_add))
        .route("/api/pending/{id}", get(api_pending_get).delete(api_pending_delete))
        .route("/api/pending/{id}/probe", post(api_pending_probe))
        .route("/api/pending/{id}/start", post(api_pending_start))
        .route("/api/open-app", post(api_open_app))
        .route("/api/pull", post(api_pull))
        .route("/api/cloud/submit", post(api_cloud_submit))
        .route("/api/cloud/jobs", get(api_cloud_jobs))
        .route("/api/jobs", get(api_jobs))
        .route("/api/jobs/clear-completed", post(api_jobs_clear_completed))
        .route("/api/jobs/clear-all", post(api_jobs_clear_all))
        .route("/api/jobs/pause-all", post(api_jobs_pause_all))
        .route("/api/jobs/resume-all", post(api_jobs_resume_all))
        .route("/api/jobs/bulk", post(api_jobs_bulk))
        .route("/api/jobs/{id}/pause", post(api_job_pause))
        .route("/api/jobs/{id}/resume", post(api_job_resume))
        .route("/api/jobs/{id}/limit", post(api_job_limit))
        .route("/api/jobs/{id}/priority", post(api_job_priority))
        .route("/api/jobs/{id}/convert", post(api_job_convert))
        .route("/api/jobs/{id}/scan", post(api_job_scan))
        .route("/api/jobs/{id}/update-url", post(api_job_update_url))
        .route("/api/jobs/{id}/verify", post(api_job_verify))
        .route("/api/jobs/{id}/open-folder", post(api_job_open_folder))
        .route("/api/jobs/{id}", delete(api_job_delete))
        .route("/api/open-downloads", post(api_open_downloads))
        .layer(middleware::from_fn(cors_middleware))
        .with_state(state.clone());

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let url = format!("http://{}", addr);
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            // Single-instance behavior: if CloudBridge is already running, open the app window.
            if open_browser {
                open_app_window(&url);
            }
            println!("CloudBridge is already running at {}", url);
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    println!("CloudBridge ready at {}", url);
    println!("Browser Extensions folder: {}", detect_extension_dir());
    println!("(100% local & offline-capable — press Ctrl+C to stop)");

    // Spawn native Windows system tray icon beside the clock.
    {
        let dl_dir = state.cfg.read().await.download_dir.clone();
        let ext_dir = PathBuf::from(detect_extension_dir());
        crate::tray::spawn_tray(url.clone(), dl_dir, ext_dir);
    }

    if open_browser {
        open_app_window(&url);
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    crate::tray::remove_tray();
    Ok(())
}

fn load_persisted_jobs(path: &PathBuf) -> Vec<TrackedJob> {
    if !path.exists() {
        return Vec::new();
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(mut jobs) = serde_json::from_str::<Vec<TrackedJob>>(&raw) else {
        return Vec::new();
    };
    // Any job left "running" before restart is safely marked "paused" for instant resume.
    for j in &mut jobs {
        if j.status == "running" {
            j.status = "paused".to_string();
            j.speed_mbps = 0.0;
            j.eta_secs = None;
            j.message = "Interrupted on restart — click Resume".to_string();
        }
    }
    jobs
}

async fn persist_jobs(state: &UiState) {
    let path = { state.cfg.read().await.jobs_state_path() };
    let jobs = state.jobs.read().await.clone();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if let Ok(json) = serde_json::to_string_pretty(&jobs) {
        let _ = write_atomic(&path, json.as_bytes());
    }
}

fn resolve_save_dir(cfg: &AppConfig, category: &str) -> PathBuf {
    if !cfg.category_folders {
        return cfg.download_dir.clone();
    }
    let sub = match category {
        "media" => "Videos & Audio",
        "archive" => "Compressed",
        "program" => "Programs",
        "document" => "Documents",
        _ => "General",
    };
    let dir = cfg.download_dir.join(sub);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn spawn_scheduler_and_resume_watcher(state: UiState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        let mut last_tip = String::new();
        let mut qos_tick: u32 = 0;
        loop {
            tick.tick().await;
            qos_tick = qos_tick.wrapping_add(1);
            {
                let list = state.jobs.read().await;
                let running: Vec<&TrackedJob> = list.iter().filter(|j| j.status == "running").collect();
                let tip = if running.is_empty() {
                    "CloudBridge — Ready".to_string()
                } else if running.len() == 1 {
                    let j = running[0];
                    format!(
                        "CloudBridge — {:.0}% · {:.1} Mbps",
                        j.progress_pct, j.speed_mbps
                    )
                } else {
                    let spd: f64 = running.iter().map(|j| j.speed_mbps).sum();
                    format!(
                        "CloudBridge — {} active · {:.1} Mbps",
                        running.len(),
                        spd
                    )
                };
                if tip != last_tip {
                    crate::tray::update_tray_tip(&tip);
                    last_tip = tip;
                }
            }
            let cfg = state.cfg.read().await.clone();
            let in_window = cfg.within_schedule_now();

            let (running_count, mut candidate_ids) = {
                let list = state.jobs.read().await;
                let running = list.iter().filter(|j| j.status == "running").count();
                let cands: Vec<(String, String, u8)> = list
                    .iter()
                    .filter(|j| {
                        j.kind == "direct"
                            && (j.status == "queued"
                                || (j.status == "scheduled" && in_window)
                                || (cfg.auto_resume_online
                                    && j.status == "failed"
                                    && {
                                        let m = j.message.to_ascii_lowercase();
                                        m.contains("connection")
                                            || m.contains("timed out")
                                            || m.contains("dns")
                                    }))
                    })
                    .map(|j| {
                        let rank = match j.priority.as_str() {
                            "high" => 0u8,
                            "low" => 2u8,
                            _ => 1u8,
                        };
                        (j.id.clone(), j.status.clone(), rank)
                    })
                    .collect();
                (running, cands)
            };
            candidate_ids.sort_by_key(|(_, _, rank)| *rank);

            // Latency-aware Smart Auto-QoS: sample RTT every ~4s while downloading.
            if !cfg.auto_qos || running_count == 0 {
                state.limiter.set_qos_factor(1.0);
            } else if qos_tick % 2 == 0 {
                let t0 = std::time::Instant::now();
                if http_client(&state)
                    .await
                    .head("https://www.google.com/robots.txt")
                    .timeout(std::time::Duration::from_secs(4))
                    .send()
                    .await
                    .is_ok()
                {
                    let rtt_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let factor = state.qos.write().await.update(rtt_ms);
                    state.limiter.set_qos_factor(factor);
                }
            }

            if candidate_ids.is_empty() || running_count >= cfg.max_active_downloads.max(1) {
                continue;
            }

            let mut slots = cfg.max_active_downloads.max(1).saturating_sub(running_count);

            let needs_net_check = candidate_ids.iter().any(|(_, s, _)| s == "failed");
            let online = if needs_net_check {
                http_client(&state)
                    .await
                    .head("https://www.google.com/robots.txt")
                    .timeout(std::time::Duration::from_secs(4))
                    .send()
                    .await
                    .is_ok()
            } else {
                true
            };

            for (id, st, _) in candidate_ids {
                if slots == 0 {
                    break;
                }
                if st == "failed" && !online {
                    continue;
                }
                let maybe_job = {
                    let list = state.jobs.read().await;
                    list.iter().find(|j| j.id == id).cloned()
                };
                if let Some(job) = maybe_job {
                    let headers = state
                        .session_headers
                        .read()
                        .await
                        .get(&job.id)
                        .cloned()
                        .unwrap_or_default();
                    let full_url = state
                        .secret_urls
                        .read()
                        .await
                        .get(&job.id)
                        .cloned()
                        .unwrap_or(job.target);
                    spawn_direct_job(
                        state.clone(),
                        job.id,
                        full_url,
                        Some(job.file_name),
                        job.concurrency.clamp(1, 32),
                        job.auto_tune,
                        job.mirrors,
                        job.expected_sha256,
                        headers,
                        job.source,
                    )
                    .await;
                    slots = slots.saturating_sub(1);
                }
            }
        }
    });
}

/// Opens the local dashboard as a standalone borderless desktop app window
/// (no tabs, no address bar) using Edge/Chrome `--app=` mode, falling back
/// to the system default browser only if neither is installed.
pub fn open_app_window(url: &str) {
    open_sized_app_window(url, 1280, 820, "app_window");
}

#[cfg(target_os = "windows")]
fn focus_existing_app_window() -> bool {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow,
        SW_RESTORE,
    };

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title.starts_with("CloudBridge — Next-Gen Download Manager") {
            let found = lparam as *mut isize;
            *found = hwnd as isize;
            return 0;
        }
        1
    }

    let mut found: isize = 0;
    unsafe {
        EnumWindows(Some(enum_proc), &mut found as *mut isize as LPARAM);
        if found != 0 {
            let hwnd = found as HWND;
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
            return true;
        }
    }
    false
}

static LAST_APP_WINDOW_LAUNCH: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
    std::sync::OnceLock::new();

pub fn open_sized_app_window(url: &str, width: u32, height: u32, profile_name: &str) {
    #[cfg(target_os = "windows")]
    {
        if profile_name == "app_window" {
            // Reuse existing dashboard window instead of spawning duplicate taskbar icons.
            if focus_existing_app_window() {
                return;
            }
            // Debounce rapid back-to-back launches while Edge is still painting its window title.
            let lock = LAST_APP_WINDOW_LAUNCH.get_or_init(|| std::sync::Mutex::new(None));
            if let Ok(mut last) = lock.lock() {
                if let Some(t) = *last {
                    if t.elapsed() < std::time::Duration::from_secs(4) {
                        return;
                    }
                }
                *last = Some(std::time::Instant::now());
            }
        }
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ];
        if let Some(browser) = candidates.iter().find(|p| std::path::Path::new(p).is_file()) {
            let mut cmd = std::process::Command::new(browser);
            cmd.arg(format!("--app={}", url))
                .arg(format!("--window-size={},{}", width, height))
                .arg("--disable-extensions")
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-background-mode")
                .arg("--disable-session-crashed-bubble")
                .arg("--hide-crash-restore-bubble")
                .arg("--disk-cache-size=1048576")
                .arg("--disable-features=msEdgeStartupBoost,Translate");
            if let Some(local) = dirs::data_local_dir() {
                let app_profile = local.join("CloudBridge").join(profile_name);
                // Always clear saved session files so Edge/Chrome never re-opens stacked duplicate
                // app or confirm windows after restart/updates.
                let def_dir = app_profile.join("Default");
                let _ = std::fs::remove_dir_all(def_dir.join("Sessions"));
                for stale in ["Current Session", "Current Tabs", "Last Session", "Last Tabs"] {
                    let _ = std::fs::remove_file(def_dir.join(stale));
                }
                let _ = std::fs::create_dir_all(&app_profile);
                cmd.arg(format!("--user-data-dir={}", app_profile.display()));
            }
            if cmd.spawn().is_ok() {
                return;
            }
        }
    }
    let _ = open::that(url);
}

async fn cors_middleware(req: Request, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors(resp.headers_mut(), &origin);
        return resp;
    }

    let mut resp = next.run(req).await;
    apply_cors(resp.headers_mut(), &origin);
    resp
}

fn apply_cors(headers: &mut axum::http::HeaderMap, origin: &str) {
    // Only allow trusted local origins & browser extensions (safe for session headers).
    let allowed = origin.starts_with("chrome-extension://")
        || origin.starts_with("moz-extension://")
        || origin.starts_with("http://127.0.0.1")
        || origin.starts_with("http://localhost");
    if allowed {
        if let Ok(v) = HeaderValue::from_str(origin) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Access-Control-Request-Private-Network"),
        );
        // Required by Chromium Local Network Access / Private Network Access (Chrome 142+).
        headers.insert(
            axum::http::HeaderName::from_static("access-control-allow-private-network"),
            HeaderValue::from_static("true"),
        );
    }
}

fn detect_extension_dir() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let sibling = exe_dir.join("extension");
            if sibling.exists() {
                return sibling.display().to_string();
            }
        }
        if let Some(root) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            let ext = root.join("extension");
            if ext.exists() {
                return ext.display().to_string();
            }
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    cwd.join("extension").display().to_string()
}

fn guess_name_from_url(url: &str) -> String {
    if crate::torrent::is_magnet_or_torrent(url) && url.trim().to_ascii_lowercase().starts_with("magnet:?") {
        return crate::torrent::guess_magnet_name(url);
    }
    let no_q = url.split(['?', '#']).next().unwrap_or(url);
    let last = no_q.rsplit('/').next().unwrap_or("");
    let decoded = percent_decode(last);
    if !decoded.is_empty() && decoded.contains('.') {
        sanitize_filename(&decoded)
    } else {
        "download.bin".to_string()
    }
}

async fn index_html() -> Html<&'static str> {
    Html(include_str!("dashboard.html"))
}

async fn confirm_html() -> Html<&'static str> {
    Html(include_str!("confirm.html"))
}

async fn remote_html() -> Html<&'static str> {
    Html(include_str!("remote.html"))
}

fn generate_pin() -> String {
    let n = (Uuid::new_v4().as_u128() % 900_000) + 100_000;
    format!("{:06}", n)
}

fn detect_lan_remote_url(port: u16) -> Option<String> {
    local_ip_address::local_ip()
        .ok()
        .map(|ip| format!("http://{}:{}/remote", ip, port.saturating_add(1)))
}

async fn remote_auth_middleware(
    State(state): State<UiState>,
    req: Request,
    next: Next,
) -> Response {
    let cfg = state.cfg.read().await;
    if !cfg.remote_enabled {
        return (StatusCode::FORBIDDEN, "Phone remote is disabled in CloudBridge Settings").into_response();
    }
    let path = req.uri().path();
    if path == "/" || path == "/remote" {
        drop(cfg);
        return next.run(req).await;
    }
    let provided = req
        .headers()
        .get("x-cloudbridge-pin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if cfg.remote_pin.is_empty() || provided != cfg.remote_pin {
        return (StatusCode::UNAUTHORIZED, "Invalid pairing PIN").into_response();
    }
    drop(cfg);
    next.run(req).await
}

async fn api_open_app(State(state): State<UiState>) -> Json<serde_json::Value> {
    let url = format!("http://127.0.0.1:{}", state.port);
    open_app_window(&url);
    Json(serde_json::json!({ "ok": true }))
}

async fn api_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "app": "CloudBridge",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn api_status(State(state): State<UiState>) -> Json<serde_json::Value> {
    let cfg = state.cfg.read().await.clone();
    let cache_stats = state.cache.stats().ok();
    let manifests = state.cache.list_manifests().unwrap_or_default();
    let (qos_note, qos_factor) = {
        let q = state.qos.read().await;
        (q.note().to_string(), q.factor())
    };
    let learned_hosts = state.host_profiles.read().await.hosts.len();
    Json(serde_json::json!({
        "download_dir": cfg.download_dir.display().to_string(),
        "cache_dir": cfg.cache_dir.display().to_string(),
        "extension_dir": detect_extension_dir(),
        "concurrency": cfg.concurrency,
        "auto_concurrency": cfg.auto_concurrency,
        "auto_qos": cfg.auto_qos,
        "tail_hedging": cfg.tail_hedging,
        "clipboard_watch": cfg.clipboard_watch,
        "qos_note": qos_note,
        "qos_factor": qos_factor,
        "learned_hosts": learned_hosts,
        "speed_limit_mbps": cfg.speed_limit_mbps,
        "auto_resume_online": cfg.auto_resume_online,
        "schedule_enabled": cfg.schedule_enabled,
        "schedule_start": cfg.schedule_start,
        "schedule_end": cfg.schedule_end,
        "within_schedule": cfg.within_schedule_now(),
        "max_active_downloads": cfg.max_active_downloads,
        "category_folders": cfg.category_folders,
        "notify_sound": cfg.notify_sound,
        "auto_extract": cfg.auto_extract,
        "auto_remux_mp4": cfg.auto_remux_mp4,
        "auto_scan_av": cfg.auto_scan_av,
        "av_scanner_path": cfg.av_scanner_path,
        "proxy_url": cfg.proxy_url,
        "on_conflict": cfg.on_conflict,
        "on_complete_action": cfg.on_complete_action,
        "remote_enabled": cfg.remote_enabled,
        "remote_pin": cfg.remote_pin,
        "remote_url": detect_lan_remote_url(state.port),
        "github_repo": cfg.github.repo,
        "github_token_configured": cfg.github_token().is_some(),
        "torrent_enabled": crate::torrent::torrent_engine_enabled(),
        "ffmpeg_available": crate::postprocess::find_ffmpeg().is_some(),
        "defender_available": crate::postprocess::find_defender().is_some(),
        "free_disk_bytes": crate::sysinfo::available_disk_bytes(&cfg.download_dir),
        "version": env!("CARGO_PKG_VERSION"),
        "endpoints": cfg.endpoints,
        "cache": cache_stats,
        "manifests": manifests,
    }))
}

async fn api_settings_get(State(state): State<UiState>) -> Json<serde_json::Value> {
    let cfg = state.cfg.read().await.clone();
    Json(serde_json::json!({
        "download_dir": cfg.download_dir.display().to_string(),
        "concurrency": cfg.concurrency,
        "auto_concurrency": cfg.auto_concurrency,
        "auto_qos": cfg.auto_qos,
        "tail_hedging": cfg.tail_hedging,
        "clipboard_watch": cfg.clipboard_watch,
        "speed_limit_mbps": cfg.speed_limit_mbps,
        "auto_resume_online": cfg.auto_resume_online,
        "schedule_enabled": cfg.schedule_enabled,
        "schedule_start": cfg.schedule_start,
        "schedule_end": cfg.schedule_end,
        "within_schedule": cfg.within_schedule_now(),
        "max_active_downloads": cfg.max_active_downloads,
        "category_folders": cfg.category_folders,
        "notify_sound": cfg.notify_sound,
        "auto_extract": cfg.auto_extract,
        "auto_remux_mp4": cfg.auto_remux_mp4,
        "auto_scan_av": cfg.auto_scan_av,
        "av_scanner_path": cfg.av_scanner_path,
        "proxy_url": cfg.proxy_url,
        "on_conflict": cfg.on_conflict,
        "on_complete_action": cfg.on_complete_action,
        "remote_enabled": cfg.remote_enabled,
        "remote_pin": cfg.remote_pin,
        "remote_url": detect_lan_remote_url(state.port),
        "github_repo": cfg.github.repo,
        "r2_public_url": cfg.r2_public_url,
        "oracle_peer_url": cfg.oracle_peer_url,
    }))
}

async fn api_settings_set(
    State(state): State<UiState>,
    Json(req): Json<SettingsUpdateReq>,
) -> impl IntoResponse {
    let snapshot = {
        let mut cfg = state.cfg.write().await;
        if let Some(c) = req.concurrency {
            cfg.concurrency = c.clamp(1, 32);
        }
        if let Some(ac) = req.auto_concurrency {
            cfg.auto_concurrency = ac;
        }
        if let Some(aq) = req.auto_qos {
            cfg.auto_qos = aq;
            if !aq {
                state.limiter.set_qos_factor(1.0);
                let _ = state.qos.try_write().map(|mut q| q.reset());
            }
        }
        if let Some(th) = req.tail_hedging {
            cfg.tail_hedging = th;
        }
        if let Some(cw) = req.clipboard_watch {
            cfg.clipboard_watch = cw;
        }
        if let Some(lim) = req.speed_limit_mbps {
            let safe = if lim.is_finite() && lim > 0.0 {
                lim.min(10000.0)
            } else {
                0.0
            };
            cfg.speed_limit_mbps = safe;
            state.limiter.set_limit_mbps(safe);
        }
        if let Some(ar) = req.auto_resume_online {
            cfg.auto_resume_online = ar;
        }
        if let Some(se) = req.schedule_enabled {
            cfg.schedule_enabled = se;
        }
        if let Some(ss) = req.schedule_start {
            if !ss.trim().is_empty() {
                cfg.schedule_start = ss.trim().to_string();
            }
        }
        if let Some(se) = req.schedule_end {
            if !se.trim().is_empty() {
                cfg.schedule_end = se.trim().to_string();
            }
        }
        if let Some(dd) = req.download_dir {
            if !dd.trim().is_empty() {
                let pb = PathBuf::from(dd.trim());
                let _ = std::fs::create_dir_all(&pb);
                cfg.download_dir = pb;
            }
        }
        if let Some(mad) = req.max_active_downloads {
            cfg.max_active_downloads = mad.clamp(1, 16);
        }
        if let Some(cf) = req.category_folders {
            cfg.category_folders = cf;
        }
        if let Some(ns) = req.notify_sound {
            cfg.notify_sound = ns;
        }
        if let Some(ae) = req.auto_extract {
            cfg.auto_extract = ae;
        }
        if let Some(ar) = req.auto_remux_mp4 {
            cfg.auto_remux_mp4 = ar;
        }
        if let Some(sa) = req.auto_scan_av {
            cfg.auto_scan_av = sa;
        }
        if let Some(sp) = req.av_scanner_path {
            cfg.av_scanner_path = sp.trim().to_string();
        }
        if let Some(px) = req.proxy_url {
            let trimmed = px.trim().to_string();
            if !trimmed.is_empty() && !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "error": "Proxy URL must start with http:// or https://" })),
                );
            }
            cfg.proxy_url = trimmed;
        }
        if let Some(ocf) = req.on_conflict {
            cfg.on_conflict = match ocf.trim().to_ascii_lowercase().as_str() {
                "overwrite" => "overwrite".to_string(),
                _ => "auto_rename".to_string(),
            };
        }
        if let Some(oc) = req.on_complete_action {
            let v = oc.trim().to_ascii_lowercase();
            cfg.on_complete_action = match v.as_str() {
                "sleep" | "shutdown" => v,
                _ => "none".to_string(),
            };
        }
        if let Some(re) = req.remote_enabled {
            cfg.remote_enabled = re;
            if re && cfg.remote_pin.trim().is_empty() {
                cfg.remote_pin = generate_pin();
            }
        }
        if req.remote_regenerate_pin.unwrap_or(false) {
            cfg.remote_pin = generate_pin();
        }
        if let Some(repo) = req.github_repo {
            cfg.github.repo = repo.trim().to_string();
        }
        if let Some(r2) = req.r2_public_url {
            cfg.r2_public_url = r2.trim().trim_end_matches('/').to_string();
        }
        if let Some(oracle) = req.oracle_peer_url {
            let trimmed = oracle.trim().trim_end_matches('/').to_string();
            cfg.oracle_peer_url = trimmed.clone();
            // Auto-register Oracle peer as a benchmarkable endpoint if provided.
            cfg.endpoints.retain(|e| e.name != "Oracle Always Free Peer");
            if !trimmed.is_empty() {
                cfg.endpoints.push(crate::config::CloudEndpoint {
                    name: "Oracle Always Free Peer".to_string(),
                    url: format!("{}/health", trimmed),
                });
            }
        }
        cfg.clone()
    };

    if let Ok(rebuilt) = build_http_client_with_proxy(Some(&snapshot.proxy_url)) {
        *state.client.write().await = rebuilt;
    }

    if let Err(e) = snapshot.save(&state.cfg_path) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "download_dir": snapshot.download_dir.display().to_string(),
            "concurrency": snapshot.concurrency,
            "auto_concurrency": snapshot.auto_concurrency,
            "auto_qos": snapshot.auto_qos,
            "tail_hedging": snapshot.tail_hedging,
            "clipboard_watch": snapshot.clipboard_watch,
            "speed_limit_mbps": snapshot.speed_limit_mbps,
            "auto_resume_online": snapshot.auto_resume_online,
            "schedule_enabled": snapshot.schedule_enabled,
            "schedule_start": snapshot.schedule_start,
            "schedule_end": snapshot.schedule_end,
            "within_schedule": snapshot.within_schedule_now(),
            "max_active_downloads": snapshot.max_active_downloads,
            "category_folders": snapshot.category_folders,
            "notify_sound": snapshot.notify_sound,
            "auto_extract": snapshot.auto_extract,
            "auto_remux_mp4": snapshot.auto_remux_mp4,
            "auto_scan_av": snapshot.auto_scan_av,
            "av_scanner_path": snapshot.av_scanner_path,
            "proxy_url": snapshot.proxy_url,
            "on_conflict": snapshot.on_conflict,
            "on_complete_action": snapshot.on_complete_action,
            "remote_enabled": snapshot.remote_enabled,
            "remote_pin": snapshot.remote_pin,
            "remote_url": detect_lan_remote_url(state.port),
            "github_repo": snapshot.github.repo,
            "r2_public_url": snapshot.r2_public_url,
            "oracle_peer_url": snapshot.oracle_peer_url,
        })),
    )
}

async fn api_probe(
    State(state): State<UiState>,
    Json(req): Json<ProbeReq>,
) -> impl IntoResponse {
    if req.url.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "URL is required" })),
        );
    }
    let headers = req.headers.unwrap_or_default();
    let client = http_client(&state).await;
    match probe_remote(&client, req.url.trim(), &headers).await {
        Ok(res) => {
            let content_dup = find_content_duplicate(&state, res.etag.as_deref(), res.total_size.unwrap_or(0)).await;
            let mut info_val = serde_json::to_value(&res).unwrap_or_default();
            if let Some(obj) = info_val.as_object_mut() {
                if let Some(name) = content_dup {
                    obj.insert("content_duplicate_name".to_string(), serde_json::Value::String(name));
                }
            }
            (StatusCode::OK, Json(serde_json::json!({ "ok": true, "info": info_val })))
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_bench(State(state): State<UiState>) -> Json<serde_json::Value> {
    let endpoints = state.cfg.read().await.endpoints.clone();
    let client = http_client(&state).await;
    let results = bench_endpoints(&client, &endpoints).await;
    Json(serde_json::json!({ "results": results }))
}

async fn api_jobs(State(state): State<UiState>) -> Json<serde_json::Value> {
    let jobs = state.jobs.read().await.clone();
    let total_speed_mbps: f64 = jobs
        .iter()
        .filter(|j| j.status == "running")
        .map(|j| j.speed_mbps)
        .sum();
    let active_threads: usize = jobs
        .iter()
        .filter(|j| j.status == "running")
        .map(|j| {
            j.segments
                .iter()
                .filter(|s| s.status == "active")
                .count()
                .max(1)
        })
        .sum();
    let total_completed_bytes: u64 = jobs
        .iter()
        .filter(|j| j.status == "completed")
        .map(|j| j.total_bytes)
        .sum();
    let running_count = jobs.iter().filter(|j| j.status == "running").count();

    Json(serde_json::json!({
        "jobs": jobs,
        "summary": {
            "total_speed_mbps": total_speed_mbps,
            "active_threads": active_threads,
            "running_count": running_count,
            "total_completed_bytes": total_completed_bytes,
            "total_jobs": jobs.len(),
        }
    }))
}

#[allow(clippy::too_many_arguments)]
async fn spawn_direct_job(
    state: UiState,
    id: String,
    url: String,
    output_name: Option<String>,
    concurrency: usize,
    auto_tune: bool,
    mirrors: Vec<String>,
    expected_sha256: Option<String>,
    headers: RequestHeaders,
    source: String,
) {
    let cfg = state.cfg.read().await.clone();
    let progress = ProgressHandle::new();
    {
        state.handles.write().await.insert(id.clone(), progress.clone());
        if headers.referer.is_some() || headers.cookie.is_some() || headers.user_agent.is_some() {
            state.session_headers.write().await.insert(id.clone(), headers.clone());
        }
    }

    let initial_name = output_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if crate::torrent::is_magnet_or_torrent(&url) {
                crate::torrent::guess_magnet_name(&url)
            } else {
                guess_name_from_url(&url)
            }
        });
    let category = classify_category(&initial_name, None);

    let job_limiter = {
        let existing_lim = { state.per_job_limiters.read().await.get(&id).cloned() };
        if let Some(l) = existing_lim {
            l
        } else {
            let saved_cap = {
                state
                    .jobs
                    .read()
                    .await
                    .iter()
                    .find(|j| j.id == id)
                    .map(|j| j.speed_limit_mbps)
                    .unwrap_or(0.0)
            };
            let lim = SpeedLimiter::new(saved_cap);
            state.per_job_limiters.write().await.insert(id.clone(), lim.clone());
            lim
        }
    };

    {
        let mut list = state.jobs.write().await;
        if let Some(existing) = list.iter_mut().find(|j| j.id == id) {
            existing.status = "running".to_string();
            existing.message = "Resuming connections…".to_string();
            existing.speed_mbps = 0.0;
            existing.auto_tune = auto_tune;
            existing.concurrency = concurrency;
            if !mirrors.is_empty() {
                existing.mirrors = mirrors.clone();
            }
            if expected_sha256.is_some() {
                existing.expected_sha256 = expected_sha256.clone();
            }
        } else {
            list.insert(
                0,
                TrackedJob {
                    id: id.clone(),
                    kind: "direct".to_string(),
                    file_name: initial_name,
                    category,
                    target: crate::ftp::redact_url_credentials(&url),
                    mirrors: mirrors.clone(),
                    save_path: cfg.download_dir.display().to_string(),
                    status: "running".to_string(),
                    progress_pct: 0.0,
                    done_bytes: 0,
                    total_bytes: 0,
                    speed_mbps: 0.0,
                    eta_secs: None,
                    chunks_done: 0,
                    chunks_total: 0,
                    concurrency,
                    auto_tune,
                    tuning_note: if auto_tune {
                        "Auto-tune: probing…".to_string()
                    } else {
                        format!("Manual: {} threads", concurrency)
                    },
                    priority: default_priority(),
                    scan_status: default_scan_status(),
                    speed_limit_mbps: 0.0,
                    resumable: true,
                    source,
                    lan_peer: None,
                    expected_sha256: expected_sha256.clone(),
                    sha256: None,
                    hash_status: "none".to_string(),
                    etag: None,
                    segments: Vec::new(),
                    message: "Connecting…".to_string(),
                    created_at: chrono::Utc::now().to_rfc3339(),
                },
            );
        }
    }
    persist_jobs(&state).await;

    let jobs_mon = state.jobs.clone();
    let id_mon = id.clone();
    let prog_mon = progress.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
        let mut last_bytes = 0u64;
        let mut last_time = std::time::Instant::now();
        let mut smoothed_mbps = 0.0f64;

        loop {
            tick.tick().await;
            let now = std::time::Instant::now();
            let dt = now.duration_since(last_time).as_secs_f64().max(0.05);
            let done = prog_mon.done_bytes.load(Ordering::Relaxed);
            let total = prog_mon.total_bytes.load(Ordering::Relaxed);
            let delta = done.saturating_sub(last_bytes);
            let inst_mbps = (delta as f64 * 8.0) / (dt * 1_000_000.0);
            smoothed_mbps = if smoothed_mbps == 0.0 {
                inst_mbps
            } else {
                smoothed_mbps * 0.55 + inst_mbps * 0.45
            };
            last_bytes = done;
            last_time = now;

            let cd = prog_mon.chunks_done.load(Ordering::Relaxed);
            let ct = prog_mon.chunks_total.load(Ordering::Relaxed);
            let resumable = prog_mon.resumable.load(Ordering::Relaxed);
            let fname = prog_mon.file_name.read().map(|s| s.clone()).unwrap_or_default();
            let spath = prog_mon.save_path.read().map(|s| s.clone()).unwrap_or_default();
            let tnote = prog_mon.tuning_note.read().map(|s| s.clone()).unwrap_or_default();
            let segs = prog_mon.segments.read().map(|s| s.clone()).unwrap_or_default();
            let tgt = prog_mon.active_threads_target.load(Ordering::Relaxed);

            let mut list = jobs_mon.write().await;
            if let Some(j) = list.iter_mut().find(|j| j.id == id_mon) {
                if j.status != "running" {
                    break;
                }
                if !fname.is_empty() {
                    j.file_name = fname;
                    j.category = classify_category(&j.file_name, None);
                }
                if !spath.is_empty() {
                    j.save_path = spath;
                }
                if !tnote.is_empty() {
                    j.tuning_note = tnote;
                }
                j.resumable = resumable;
                j.done_bytes = done;
                j.total_bytes = total;
                j.speed_mbps = smoothed_mbps;
                j.chunks_done = cd;
                j.chunks_total = ct;
                j.segments = segs;
                if total > 0 {
                    j.progress_pct = ((done as f64 / total as f64) * 100.0).min(100.0);
                    let remaining = total.saturating_sub(done) as f64;
                    let bps = (smoothed_mbps * 1_000_000.0) / 8.0;
                    j.eta_secs = if bps > 100.0 {
                        Some((remaining / bps).ceil() as u64)
                    } else {
                        None
                    };
                    j.message = format!("{:.1}% · {} active target", j.progress_pct, tgt);
                } else if ct > 0 {
                    j.progress_pct = ((cd as f64 / ct as f64) * 100.0).min(99.9);
                    j.eta_secs = None;
                    j.message = format!("HLS {}/{} segments ({:.1}%)", cd, ct, j.progress_pct);
                }
            } else {
                break;
            }
        }
    });

    let hls_headers = headers.clone();
    let hls_output_name = output_name.clone();
    let max_retries = cfg.max_retries;
    let initial_threads_hint = state
        .host_profiles
        .read()
        .await
        .suggested_threads(&url, concurrency);
    let url_for_profile = url.clone();
    let opts = DownloadOptions {
        concurrency,
        auto_tune,
        max_retries: cfg.max_retries,
        retry_backoff_secs: cfg.retry_backoff_secs,
        lan_peer_url: None,
        output_name: output_name.clone(),
        mirrors,
        headers,
        expected_sha256: expected_sha256.clone(),
        limiter: Some(state.limiter.clone()),
        job_limiter: Some(job_limiter.clone()),
        auto_rename_on_conflict: cfg.on_conflict == "auto_rename",
        initial_threads_hint,
        tail_hedging: cfg.tail_hedging,
    };

    let target_dir = {
        let name_for_cat = output_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if crate::torrent::is_magnet_or_torrent(&url) {
                    crate::torrent::guess_magnet_name(&url)
                } else {
                    guess_name_from_url(&url)
                }
            });
        let cat = classify_category(&name_for_cat, None);
        resolve_save_dir(&cfg, &cat)
    };

    let ftp_expected_sha = expected_sha256.clone();
    let retry_backoff_secs = cfg.retry_backoff_secs;
    let client_for_task = http_client(&state).await;
    tokio::spawn(async move {
        let res = if crate::torrent::is_magnet_or_torrent(&url) {
            crate::torrent::download_torrent(&url, &target_dir, Some(progress.clone())).await
        } else if crate::ftp::is_ftp_url(&url) {
            crate::ftp::download_ftp(
                &url,
                &target_dir,
                hls_output_name.as_deref(),
                max_retries,
                retry_backoff_secs,
                ftp_expected_sha.as_deref(),
                Some(state.limiter.clone()),
                Some(job_limiter.clone()),
                Some(progress.clone()),
            )
            .await
        } else if crate::dash::is_dash_url(&url) {
            crate::dash::download_dash(
                &client_for_task,
                &url,
                &target_dir,
                hls_output_name.as_deref(),
                concurrency,
                max_retries,
                &hls_headers,
                Some(state.limiter.clone()),
                Some(job_limiter.clone()),
                Some(progress.clone()),
            )
            .await
        } else if crate::hls::is_hls_url(&url) {
            crate::hls::download_hls(
                &client_for_task,
                &url,
                &target_dir,
                hls_output_name.as_deref(),
                concurrency,
                max_retries,
                &hls_headers,
                Some(state.limiter.clone()),
                Some(job_limiter.clone()),
                Some(progress.clone()),
            )
            .await
        } else {
            download_direct(
                &client_for_task,
                &url,
                &target_dir,
                &opts,
                Some(progress.clone()),
            )
            .await
        };

        state.handles.write().await.remove(&id);
        let mut completed_file_to_extract: Option<String> = None;
        let mut completed_hash_ok = true;
        let mut profile_sample: Option<(usize, f64)> = None;
        {
            let mut list = state.jobs.write().await;
            if let Some(j) = list.iter_mut().find(|j| j.id == id) {
                j.speed_mbps = 0.0;
                j.eta_secs = Some(0);
                if let Ok(segs) = progress.segments.read() {
                    j.segments = segs.clone();
                }
                match res {
                    Ok(rep) => {
                        j.status = "completed".to_string();
                        j.file_name = rep.file_name;
                        j.category = classify_category(&j.file_name, None);
                        j.save_path = rep.output_path.clone();
                        j.progress_pct = 100.0;
                        j.done_bytes = rep.total_bytes;
                        j.total_bytes = rep.total_bytes;
                        j.chunks_done = rep.chunks_total;
                        j.chunks_total = rep.chunks_total;
                        j.sha256 = rep.sha256;
                        j.hash_status = rep.hash_status.clone();
                        j.etag = rep.etag.clone();
                        j.tuning_note = rep.tuning_note;
                        if rep.used_parallel_ranges && rep.downloaded_bytes >= 512 * 1024 {
                            profile_sample = Some((rep.chunks_total.min(concurrency).max(1), rep.effective_mbps));
                        }
                        completed_hash_ok = rep.hash_status != "mismatch";
                        completed_file_to_extract = Some(rep.output_path);
                        let hash_tag = match rep.hash_status.as_str() {
                            "verified" => " · SHA-256 Verified",
                            "mismatch" => " · HASH MISMATCH!",
                            "computed" => " · SHA-256 Ready",
                            _ => "",
                        };
                        j.message = format!(
                            "Completed in {:.2}s ({:.2} Mbps){}",
                            rep.elapsed_secs, rep.effective_mbps, hash_tag
                        );
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains(PAUSED_SENTINEL) {
                            j.status = "paused".to_string();
                            j.eta_secs = None;
                            j.message = "Paused — resume anytime".to_string();
                        } else if msg.contains(CANCELLED_SENTINEL) {
                            j.status = "cancelled".to_string();
                            j.eta_secs = None;
                            j.message = "Cancelled".to_string();
                        } else {
                            j.status = "failed".to_string();
                            j.eta_secs = None;
                            j.message = msg;
                        }
                    }
                }
            }
        }
        persist_jobs(&state).await;

        if let Some((best_thr, mbps)) = profile_sample {
            if url_for_profile.starts_with("http://") || url_for_profile.starts_with("https://") {
                let save_path = {
                    let c = state.cfg.read().await;
                    crate::profiles::HostProfileStore::default_path(&c.cache_dir)
                };
                let mut prof = state.host_profiles.write().await;
                prof.record_sample(&url_for_profile, best_thr, mbps);
                prof.save(&save_path);
            }
        }

        let (do_extract, do_remux, do_scan, scanner_path, on_complete) = {
            let c = state.cfg.read().await;
            (
                c.auto_extract,
                c.auto_remux_mp4,
                c.auto_scan_av,
                c.av_scanner_path.clone(),
                c.on_complete_action.clone(),
            )
        };
        let mut active_file_path = completed_file_to_extract;
        if do_remux && completed_hash_ok {
            if let Some(ref fp) = active_file_path {
                if fp.to_ascii_lowercase().ends_with(".ts") {
                    if let Ok(mp4_path) = crate::postprocess::remux_to_mp4(std::path::Path::new(fp)) {
                        let new_sp = mp4_path.display().to_string();
                        let new_name = mp4_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("video.mp4")
                            .to_string();
                        let mut list = state.jobs.write().await;
                        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
                            j.save_path = new_sp.clone();
                            j.file_name = new_name;
                            j.message.push_str(" · Remuxed MP4");
                        }
                        drop(list);
                        active_file_path = Some(new_sp);
                        persist_jobs(&state).await;
                    }
                }
            }
        }
        if do_scan {
            if let Some(ref fp) = active_file_path {
                let outcome = crate::postprocess::scan_file(std::path::Path::new(fp), &scanner_path);
                let (st_lbl, note) = match outcome {
                    crate::postprocess::ScanOutcome::Clean => ("clean", " · AV Clean"),
                    crate::postprocess::ScanOutcome::ThreatFound => ("threat", " · AV THREAT DETECTED!"),
                    crate::postprocess::ScanOutcome::Skipped(_) => ("skipped", ""),
                };
                let mut list = state.jobs.write().await;
                if let Some(j) = list.iter_mut().find(|j| j.id == id) {
                    j.scan_status = st_lbl.to_string();
                    if !note.is_empty() {
                        j.message.push_str(note);
                    }
                }
                drop(list);
                persist_jobs(&state).await;
            }
        }
        if do_extract && completed_hash_ok {
            if let Some(fp) = active_file_path {
                if try_auto_extract(&fp) {
                    let mut list = state.jobs.write().await;
                    if let Some(j) = list.iter_mut().find(|j| j.id == id) {
                        j.message.push_str(" · Extracted");
                    }
                    drop(list);
                    persist_jobs(&state).await;
                }
            }
        }

        if on_complete == "sleep" || on_complete == "shutdown" {
            let remaining = {
                let list = state.jobs.read().await;
                list.iter()
                    .filter(|j| j.status == "running" || j.status == "queued")
                    .count()
            };
            if remaining == 0 && !state.jobs.read().await.is_empty() {
                trigger_power_action(&on_complete);
            }
        }
    });
}

fn url_without_query(url: &str) -> &str {
    url.split('?').next().unwrap_or(url).trim_end_matches('/')
}

async fn handle_add_direct(
    state: UiState,
    req: DirectFetchReq,
    default_source: &str,
) -> (StatusCode, Json<serde_json::Value>) {
    let trimmed_url = req.url.trim().to_string();
    if trimmed_url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "URL is required" })),
        );
    }
    let is_magnet = crate::torrent::is_magnet_or_torrent(&trimmed_url);
    if is_magnet && !crate::torrent::torrent_engine_enabled() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "BitTorrent/magnet support is optional — rebuild with: cargo build --release --features torrent"
            })),
        );
    }
    if !is_magnet
        && !trimmed_url.starts_with("http://")
        && !trimmed_url.starts_with("https://")
        && !trimmed_url.starts_with("ftp://")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "Enter a valid http/https/ftp URL or magnet: link" })),
        );
    }
    if (crate::hls::is_hls_url(&trimmed_url) || crate::dash::is_dash_url(&trimmed_url))
        && crate::hls::is_restricted_host(&trimmed_url)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": "This domain is excluded from CloudBridge streaming downloads."
            })),
        );
    }

    let candidate_name = req
        .output_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| guess_name_from_url(&trimmed_url));
    let candidate_base = url_without_query(&trimmed_url).to_ascii_lowercase();
    let generic_name = candidate_name.eq_ignore_ascii_case("download.bin");
    let headers = req.headers.unwrap_or_default();

    // Prevent duplicate downloads (exact URL, same non-generic filename, or same base path).
    let existing_match = {
        let list = state.jobs.read().await;
        list.iter()
            .find(|j| {
                if j.kind != "direct" {
                    return false;
                }
                let exact_url = j.target.trim() == trimmed_url;
                let same_file = !generic_name && j.file_name.eq_ignore_ascii_case(&candidate_name);
                let same_base = !generic_name
                    && url_without_query(&j.target).eq_ignore_ascii_case(&candidate_base);

                match j.status.as_str() {
                    "running" | "paused" | "scheduled" => exact_url || same_file || same_base,
                    "completed" => exact_url && PathBuf::from(&j.save_path).is_file(),
                    _ => false,
                }
            })
            .cloned()
    };

    if let Some(existing) = existing_match {
        if existing.status == "running" {
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "duplicate": true,
                    "status": "running",
                    "id": existing.id,
                    "message": format!("Already downloading: {}", existing.file_name),
                })),
            );
        }
        if existing.status == "completed" {
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "duplicate": true,
                    "status": "completed",
                    "id": existing.id,
                    "message": format!("Already downloaded: {}", existing.file_name),
                })),
            );
        }
        // If paused or scheduled, reuse & resume the existing entry instead of spawning a duplicate!
        let cfg = state.cfg.read().await.clone();
        let concurrency = req
            .concurrency
            .unwrap_or(existing.concurrency.max(cfg.concurrency))
            .clamp(1, 32);
        let auto_tune = req.auto_tune.unwrap_or(existing.auto_tune);
        {
            let mut list = state.jobs.write().await;
            if let Some(j) = list.iter_mut().find(|j| j.id == existing.id) {
                j.target = trimmed_url.clone();
            }
        }
        spawn_direct_job(
            state,
            existing.id.clone(),
            trimmed_url,
            Some(existing.file_name.clone()),
            concurrency,
            auto_tune,
            if req.mirrors.is_empty() {
                existing.mirrors
            } else {
                req.mirrors
            },
            req.expected_sha256.or(existing.expected_sha256),
            headers,
            existing.source,
        )
        .await;
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "ok": true,
                "duplicate": true,
                "resumed": true,
                "status": "running",
                "id": existing.id,
                "message": format!("Resumed existing download: {}", existing.file_name),
            })),
        );
    }

    let cfg = state.cfg.read().await.clone();
    let id = Uuid::new_v4().to_string();
    let concurrency = req.concurrency.unwrap_or(cfg.concurrency).clamp(1, 32);
    let auto_tune = req.auto_tune.unwrap_or(cfg.auto_concurrency);
    let source = req.source.unwrap_or_else(|| default_source.to_string());

    // Queue as "scheduled" if requested outside window OR "queued" if max simultaneous reached.
    let should_schedule = req.scheduled.unwrap_or(false) && !cfg.within_schedule_now();
    let active_now = {
        let list = state.jobs.read().await;
        list.iter().filter(|j| j.status == "running").count()
    };
    let should_queue = !should_schedule && active_now >= cfg.max_active_downloads.max(1);
    if should_schedule || should_queue {
        let initial_name = candidate_name;
        let cat = classify_category(&initial_name, None);
        let save_dir = resolve_save_dir(&cfg, &cat);
        if headers.referer.is_some() || headers.cookie.is_some() || headers.user_agent.is_some() {
            state.session_headers.write().await.insert(id.clone(), headers);
        }
        if crate::ftp::is_ftp_url(&trimmed_url) && trimmed_url != crate::ftp::redact_url_credentials(&trimmed_url) {
            state.secret_urls.write().await.insert(id.clone(), trimmed_url.clone());
        }
        let st = if should_schedule { "scheduled" } else { "queued" };
        let note = if should_schedule {
            format!("Waiting for schedule ({}–{})", cfg.schedule_start, cfg.schedule_end)
        } else {
            format!("Queued (max {} simultaneous)", cfg.max_active_downloads.max(1))
        };
        state.jobs.write().await.insert(
            0,
            TrackedJob {
                id: id.clone(),
                kind: "direct".to_string(),
                category: cat,
                file_name: initial_name,
                target: crate::ftp::redact_url_credentials(&trimmed_url),
                mirrors: req.mirrors,
                save_path: save_dir.display().to_string(),
                status: st.to_string(),
                progress_pct: 0.0,
                done_bytes: 0,
                total_bytes: 0,
                speed_mbps: 0.0,
                eta_secs: None,
                chunks_done: 0,
                chunks_total: 0,
                concurrency,
                auto_tune,
                tuning_note: note.clone(),
                priority: default_priority(),
                scan_status: default_scan_status(),
                speed_limit_mbps: req.speed_limit_mbps.unwrap_or(0.0).max(0.0),
                resumable: true,
                source,
                lan_peer: None,
                expected_sha256: req.expected_sha256,
                sha256: None,
                hash_status: "none".to_string(),
                etag: None,
                segments: Vec::new(),
                message: note,
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        );
        persist_jobs(&state).await;
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "ok": true, "id": id, "scheduled": should_schedule, "queued": should_queue })),
        );
    }

    let requested_limit = req.speed_limit_mbps.unwrap_or(0.0);
    let safe_limit = if requested_limit.is_finite() && requested_limit > 0.0 {
        requested_limit.min(10000.0)
    } else {
        0.0
    };
    if safe_limit > 0.0 {
        state
            .per_job_limiters
            .write()
            .await
            .insert(id.clone(), SpeedLimiter::new(safe_limit));
    }

    if crate::ftp::is_ftp_url(&trimmed_url) && trimmed_url != crate::ftp::redact_url_credentials(&trimmed_url) {
        state
            .secret_urls
            .write()
            .await
            .insert(id.clone(), trimmed_url.clone());
    }

    spawn_direct_job(
        state.clone(),
        id.clone(),
        trimmed_url,
        req.output_name.filter(|s| !s.trim().is_empty()),
        concurrency,
        auto_tune,
        req.mirrors,
        req.expected_sha256.filter(|s| !s.trim().is_empty()),
        headers,
        source,
    )
    .await;
    if safe_limit > 0.0 {
        let mut list = state.jobs.write().await;
        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
            j.speed_limit_mbps = safe_limit;
        }
        drop(list);
        persist_jobs(&state).await;
    }

    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true, "id": id })),
    )
}

async fn api_fetch(
    State(state): State<UiState>,
    Json(req): Json<DirectFetchReq>,
) -> impl IntoResponse {
    handle_add_direct(state, req, "app").await
}

async fn api_extension_add(
    State(state): State<UiState>,
    Json(req): Json<DirectFetchReq>,
) -> impl IntoResponse {
    // Confirmation dialog (default for browser captures unless confirm: false).
    if req.confirm.unwrap_or(false) {
        let trimmed_url = req.url.trim().to_string();
        if trimmed_url.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "error": "URL is required" })),
            );
        }
        let is_magnet = crate::torrent::is_magnet_or_torrent(&trimmed_url);
    if is_magnet && !crate::torrent::torrent_engine_enabled() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "BitTorrent/magnet support is optional — rebuild with: cargo build --release --features torrent"
            })),
        );
    }
    if !is_magnet
        && !trimmed_url.starts_with("http://")
        && !trimmed_url.starts_with("https://")
        && !trimmed_url.starts_with("ftp://")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "Enter a valid http/https/ftp URL or magnet: link" })),
        );
    }
    if (crate::hls::is_hls_url(&trimmed_url) || crate::dash::is_dash_url(&trimmed_url))
        && crate::hls::is_restricted_host(&trimmed_url)
    {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "This domain is excluded from CloudBridge HLS downloads."
                })),
            );
        }
        let cfg = state.cfg.read().await.clone();
        let has_explicit_name = req
            .output_name
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let file_name = req
            .output_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| guess_name_from_url(&trimmed_url));

        // Prune stale pending entries (> 15 min) and reuse active match.
        // Suppress rapid duplicate popups within 5s, but reopen if user closed the dialog with X and re-clicked.
        let base_url = url_without_query(&trimmed_url).to_ascii_lowercase();
        let existing_match = {
            let mut map = state.pending.write().await;
            map.retain(|_, p| p.created_at.elapsed() < std::time::Duration::from_secs(900));
            map.values()
                .find(|p| {
                    p.url == trimmed_url
                        || (!file_name.eq_ignore_ascii_case("download.bin")
                            && (p.file_name.eq_ignore_ascii_case(&file_name)
                                || url_without_query(&p.url).eq_ignore_ascii_case(&base_url)))
                })
                .map(|p| (p.id.clone(), p.created_at.elapsed()))
        };
        if let Some((pid, age)) = existing_match {
            if age >= std::time::Duration::from_secs(5) {
                let confirm_url = format!("http://127.0.0.1:{}/confirm?id={}", state.port, pid);
                open_sized_app_window(&confirm_url, 560, 420, "confirm_window");
            }
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "pending": true,
                    "duplicate": true,
                    "pending_id": pid,
                    "captured_by": "CloudBridge",
                })),
            );
        }

        let pid = Uuid::new_v4().to_string();
        let entry = PendingDownload {
            id: pid.clone(),
            url: trimmed_url,
            file_name,
            has_explicit_name,
            concurrency: req.concurrency.unwrap_or(cfg.concurrency).clamp(1, 32),
            auto_tune: req.auto_tune.unwrap_or(cfg.auto_concurrency),
            headers: req.headers.unwrap_or_default(),
            source: req.source.unwrap_or_else(|| "chrome".to_string()),
            created_at: std::time::Instant::now(),
        };
        state.pending.write().await.insert(pid.clone(), entry);

        let confirm_url = format!("http://127.0.0.1:{}/confirm?id={}", state.port, pid);
        println!("[CloudBridge] Extension capture popup opened: {}", entry_name_log(&state, &pid).await);
        open_sized_app_window(&confirm_url, 560, 420, "confirm_window");

        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "ok": true,
                "pending": true,
                "pending_id": pid,
                "captured_by": "CloudBridge",
            })),
        );
    }

    let (status, mut json) = handle_add_direct(state, req, "chrome").await;
    if let Some(obj) = json.0.as_object_mut() {
        obj.insert(
            "captured_by".to_string(),
            serde_json::Value::String("CloudBridge".to_string()),
        );
    }
    (status, json)
}

async fn api_pending_get(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let maybe = state.pending.read().await.get(&id).cloned();
    let Some(p) = maybe else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "pending download not found" })),
        );
    };
    let dl_dir = state.cfg.read().await.download_dir.display().to_string();
    let base = url_without_query(&p.url).to_ascii_lowercase();
    let generic = p.file_name.eq_ignore_ascii_case("download.bin");
    let dup = {
        let list = state.jobs.read().await;
        list.iter()
            .find(|j| {
                if j.kind != "direct" {
                    return false;
                }
                let exact = j.target.trim() == p.url.trim();
                let same_file = !generic && j.file_name.eq_ignore_ascii_case(&p.file_name);
                let same_base = !generic && url_without_query(&j.target).eq_ignore_ascii_case(&base);
                match j.status.as_str() {
                    "running" | "paused" | "scheduled" => exact || same_file || same_base,
                    "completed" => exact && PathBuf::from(&j.save_path).is_file(),
                    _ => false,
                }
            })
            .map(|j| (j.status.clone(), j.file_name.clone()))
    };
    let (duplicate_status, duplicate_message) = match dup {
        Some((st, name)) if st == "running" => (Some(st), Some(format!("Already downloading: {}", name))),
        Some((st, name)) if st == "paused" => (Some(st), Some(format!("Already paused — clicking Start will resume: {}", name))),
        Some((st, name)) if st == "completed" => (Some(st), Some(format!("Already downloaded: {}", name))),
        Some((st, name)) => (Some(st), Some(format!("Already in queue: {}", name))),
        None => (None, None),
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "id": p.id,
            "url": p.url,
            "file_name": p.file_name,
            "has_explicit_name": p.has_explicit_name,
            "concurrency": p.concurrency,
            "auto_tune": p.auto_tune,
            "download_dir": dl_dir,
            "duplicate_status": duplicate_status,
            "duplicate_message": duplicate_message,
        })),
    )
}

async fn api_pending_probe(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let maybe = state.pending.read().await.get(&id).cloned();
    let Some(p) = maybe else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "not found" })),
        );
    };
    if crate::torrent::is_magnet_or_torrent(&p.url) {
        let suggested = if p.url.trim().to_ascii_lowercase().starts_with("magnet:?") {
            crate::torrent::guess_magnet_name(&p.url)
        } else {
            p.file_name.clone()
        };
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "info": {
                    "total_size": 0,
                    "accept_ranges": true,
                    "torrent": true,
                    "file_name": suggested,
                }
            })),
        );
    }
    if crate::hls::is_hls_url(&p.url) {
        let suggested = if p.file_name.to_ascii_lowercase().ends_with(".m3u8") {
            format!("{}.mp4", &p.file_name[..p.file_name.len() - 5])
        } else {
            p.file_name.clone()
        };
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "info": {
                    "total_size": 0,
                    "accept_ranges": true,
                    "hls": true,
                    "file_name": suggested,
                }
            })),
        );
    }
    if crate::dash::is_dash_url(&p.url) {
        let suggested = if p.file_name.to_ascii_lowercase().ends_with(".mpd") {
            format!("{}.mp4", &p.file_name[..p.file_name.len() - 4])
        } else {
            p.file_name.clone()
        };
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "info": {
                    "total_size": 0,
                    "accept_ranges": true,
                    "dash": true,
                    "file_name": suggested,
                }
            })),
        );
    }
    if crate::ftp::is_ftp_url(&p.url) {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "info": {
                    "total_size": 0,
                    "accept_ranges": true,
                    "file_name": p.file_name,
                }
            })),
        );
    }
    let client = http_client(&state).await;
    match probe_remote(&client, &p.url, &p.headers).await {
        Ok(info) => {
            let content_dup = find_content_duplicate(&state, info.etag.as_deref(), info.total_size.unwrap_or(0)).await;
            let mut info_val = serde_json::to_value(&info).unwrap_or_default();
            if let Some(obj) = info_val.as_object_mut() {
                if let Some(name) = content_dup {
                    obj.insert("content_duplicate_name".to_string(), serde_json::Value::String(name));
                }
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "info": info_val })),
            )
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_pending_start(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Json(req): Json<PendingStartReq>,
) -> impl IntoResponse {
    let maybe = state.pending.write().await.remove(&id);
    let Some(p) = maybe else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "pending download not found" })),
        );
    };
    let open_main = req.open_app.unwrap_or(true);
    let fetch_req = DirectFetchReq {
        url: p.url,
        output_name: req.file_name.filter(|s| !s.trim().is_empty()).or(Some(p.file_name)),
        concurrency: req.concurrency.or(Some(p.concurrency)),
        auto_tune: req.auto_tune.or(Some(p.auto_tune)),
        mirrors: Vec::new(),
        expected_sha256: None,
        headers: Some(p.headers),
        scheduled: req.scheduled,
        confirm: Some(false),
        speed_limit_mbps: None,
        source: Some(p.source),
    };
    let port = state.port;
    let res = handle_add_direct(state, fetch_req, "chrome").await;
    if open_main && res.0.is_success() {
        open_app_window(&format!("http://127.0.0.1:{}", port));
    }
    res
}

async fn api_pending_delete(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> Json<serde_json::Value> {
    state.pending.write().await.remove(&id);
    Json(serde_json::json!({ "ok": true }))
}

async fn api_pull(
    State(state): State<UiState>,
    Json(req): Json<PullManifestReq>,
) -> impl IntoResponse {
    if req.manifest.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "manifest URL or path is required" })),
        );
    }
    let cfg = state.cfg.read().await.clone();
    let id = Uuid::new_v4().to_string();
    let progress = ProgressHandle::new();
    let conc = req.concurrency.unwrap_or(cfg.concurrency).clamp(1, 32);
    let lan_peer = req.lan_peer.filter(|s| !s.trim().is_empty());

    {
        state.handles.write().await.insert(id.clone(), progress.clone());
        state.jobs.write().await.insert(
            0,
            TrackedJob {
                id: id.clone(),
                kind: "manifest".to_string(),
                file_name: guess_name_from_url(req.manifest.trim()),
                category: "archive".to_string(),
                target: req.manifest.trim().to_string(),
                mirrors: Vec::new(),
                save_path: cfg.download_dir.display().to_string(),
                status: "running".to_string(),
                progress_pct: 0.0,
                done_bytes: 0,
                total_bytes: 0,
                speed_mbps: 0.0,
                eta_secs: None,
                chunks_done: 0,
                chunks_total: 0,
                concurrency: conc,
                auto_tune: false,
                tuning_note: "Manifest verified pull".to_string(),
                priority: default_priority(),
                scan_status: default_scan_status(),
                speed_limit_mbps: 0.0,
                resumable: true,
                source: "cloud".to_string(),
                lan_peer: lan_peer.clone(),
                expected_sha256: None,
                sha256: None,
                hash_status: "none".to_string(),
                etag: None,
                segments: Vec::new(),
                message: "Fetching manifest…".to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        );
    }
    persist_jobs(&state).await;

    let id_mon = id.clone();
    let jobs_mon = state.jobs.clone();
    let prog_mon = progress.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
        let mut last_bytes = 0u64;
        let mut last_time = std::time::Instant::now();
        loop {
            tick.tick().await;
            let dt = last_time.elapsed().as_secs_f64().max(0.05);
            let done = prog_mon.done_bytes.load(Ordering::Relaxed);
            let total = prog_mon.total_bytes.load(Ordering::Relaxed);
            let mbps = (done.saturating_sub(last_bytes) as f64 * 8.0) / (dt * 1_000_000.0);
            last_bytes = done;
            last_time = std::time::Instant::now();

            let cd = prog_mon.chunks_done.load(Ordering::Relaxed);
            let ct = prog_mon.chunks_total.load(Ordering::Relaxed);
            let fname = prog_mon.file_name.read().map(|s| s.clone()).unwrap_or_default();
            let segs = prog_mon.segments.read().map(|s| s.clone()).unwrap_or_default();

            let mut list = jobs_mon.write().await;
            if let Some(j) = list.iter_mut().find(|j| j.id == id_mon) {
                if j.status != "running" {
                    break;
                }
                if !fname.is_empty() {
                    j.file_name = fname;
                    j.category = classify_category(&j.file_name, None);
                }
                j.done_bytes = done;
                j.total_bytes = total;
                j.speed_mbps = mbps;
                j.chunks_done = cd;
                j.chunks_total = ct;
                j.segments = segs;
                if total > 0 {
                    j.progress_pct = ((done as f64 / total as f64) * 100.0).min(100.0);
                    j.message = format!("{}/{} chunks verified", cd, ct);
                }
            } else {
                break;
            }
        }
    });

    let opts = DownloadOptions {
        concurrency: conc,
        auto_tune: false,
        max_retries: cfg.max_retries,
        retry_backoff_secs: cfg.retry_backoff_secs,
        lan_peer_url: lan_peer,
        output_name: None,
        mirrors: Vec::new(),
        headers: RequestHeaders::default(),
        expected_sha256: None,
        limiter: Some(state.limiter.clone()),
        job_limiter: None,
        auto_rename_on_conflict: false,
        initial_threads_hint: None,
        tail_hedging: false,
    };
    let manifest_src = req.manifest.trim().to_string();
    let id_task = id.clone();

    let client_pull = http_client(&state).await;
    tokio::spawn(async move {
        let res = pull_manifest(
            &client_pull,
            &manifest_src,
            &cfg.download_dir,
            &state.cache,
            &opts,
            Some(progress.clone()),
        )
        .await;
        state.handles.write().await.remove(&id_task);
        {
            let mut list = state.jobs.write().await;
            if let Some(j) = list.iter_mut().find(|j| j.id == id_task) {
                j.speed_mbps = 0.0;
                if let Ok(segs) = progress.segments.read() {
                    j.segments = segs.clone();
                }
                match res {
                    Ok(rep) => {
                        j.status = "completed".to_string();
                        j.file_name = rep.file_name;
                        j.category = classify_category(&j.file_name, None);
                        j.save_path = rep.output_path;
                        j.progress_pct = 100.0;
                        j.done_bytes = rep.total_bytes;
                        j.total_bytes = rep.total_bytes;
                        j.chunks_done = rep.chunks_total;
                        j.chunks_total = rep.chunks_total;
                        j.sha256 = rep.sha256;
                        j.hash_status = rep.hash_status;
                        j.message = format!(
                            "SHA-256 Verified · cache {}, LAN {}, cloud {}",
                            rep.chunks_from_cache, rep.chunks_from_lan, rep.chunks_from_cloud
                        );
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains(PAUSED_SENTINEL) {
                            j.status = "paused".to_string();
                            j.message = "Paused — resume anytime".to_string();
                        } else if msg.contains(CANCELLED_SENTINEL) {
                            j.status = "cancelled".to_string();
                            j.message = "Cancelled".to_string();
                        } else {
                            j.status = "failed".to_string();
                            j.message = msg;
                        }
                    }
                }
            }
        }
        persist_jobs(&state).await;
    });

    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true, "id": id })),
    )
}

async fn api_job_pause(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Some(h) = state.handles.read().await.get(&id) {
        h.paused.store(true, Ordering::Relaxed);
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "ok": false, "error": "job not active" })),
    )
}

async fn api_job_resume(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let maybe_job = {
        let list = state.jobs.read().await;
        list.iter().find(|j| j.id == id).cloned()
    };
    let Some(job) = maybe_job else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    };
    if job.status == "running" {
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }
    if job.kind == "direct" {
        let headers = state
            .session_headers
            .read()
            .await
            .get(&job.id)
            .cloned()
            .unwrap_or_default();
        let full_url = state
            .secret_urls
            .read()
            .await
            .get(&job.id)
            .cloned()
            .unwrap_or(job.target);
        spawn_direct_job(
            state,
            job.id,
            full_url,
            Some(job.file_name),
            job.concurrency.clamp(1, 32),
            job.auto_tune,
            job.mirrors,
            job.expected_sha256,
            headers,
            job.source,
        )
        .await;
        return (StatusCode::ACCEPTED, Json(serde_json::json!({ "ok": true })));
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "ok": false, "error": "Re-trigger manifest pull to resume" })),
    )
}

async fn api_job_verify(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Json(req): Json<VerifyReq>,
) -> impl IntoResponse {
    let save_path = {
        let list = state.jobs.read().await;
        list.iter().find(|j| j.id == id).map(|j| j.save_path.clone())
    };
    let Some(sp) = save_path else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    };
    let path = PathBuf::from(&sp);
    if !path.is_file() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "file not found on disk" })),
        );
    }
    let Ok((actual, _)) = sha256_file(&path) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": "failed reading file" })),
        );
    };
    let status = if let Some(exp) = req
        .expected_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if actual.eq_ignore_ascii_case(exp) {
            "verified"
        } else {
            "mismatch"
        }
    } else {
        "computed"
    };
    {
        let mut list = state.jobs.write().await;
        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
            j.sha256 = Some(actual.clone());
            j.hash_status = status.to_string();
            if let Some(exp) = req.expected_sha256 {
                if !exp.trim().is_empty() {
                    j.expected_sha256 = Some(exp.trim().to_ascii_lowercase());
                }
            }
        }
    }
    persist_jobs(&state).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "sha256": actual, "hash_status": status })),
    )
}

async fn api_job_delete(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Query(q): Query<DeleteJobQuery>,
) -> impl IntoResponse {
    if let Some(h) = state.handles.read().await.get(&id) {
        h.cancelled.store(true, Ordering::Relaxed);
    }
    let removed = {
        let mut jobs = state.jobs.write().await;
        let info = jobs
            .iter()
            .find(|j| j.id == id)
            .map(|j| (j.save_path.clone(), j.target.clone(), j.file_name.clone()));
        jobs.retain(|j| j.id != id);
        info
    };
    let mut deleted_file = false;
    if let Some((sp, tgt, fname)) = removed {
        let p = PathBuf::from(&sp);
        if crate::hls::is_hls_url(&tgt) {
            let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
            crate::hls::cleanup_hls_resume_dir(parent, &tgt, &fname);
        }
        if crate::dash::is_dash_url(&tgt) {
            let parent = p.parent().unwrap_or_else(|| std::path::Path::new("."));
            crate::dash::cleanup_dash_resume_dir(parent, &tgt, &fname);
        }
        if q.delete_file {
            if p.is_file() && std::fs::remove_file(&p).is_ok() {
                deleted_file = true;
            }
            let part = PathBuf::from(format!("{}.part", sp));
            let st = PathBuf::from(format!("{}.cbstate.json", sp));
            let _ = std::fs::remove_file(part);
            let _ = std::fs::remove_file(st);
        }
    }
    state.session_headers.write().await.remove(&id);
    state.secret_urls.write().await.remove(&id);
    state.per_job_limiters.write().await.remove(&id);
    persist_jobs(&state).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "deleted_file": deleted_file })),
    )
}

fn try_auto_extract(file_path: &str) -> bool {
    let lower = file_path.to_ascii_lowercase();
    let supported = lower.ends_with(".zip")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz");
    if !supported {
        return false;
    }
    let p = PathBuf::from(file_path);
    let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("extracted");
    let fname_lower = fname.to_ascii_lowercase();
    let stem = if fname_lower.ends_with(".tar.gz") || fname_lower.ends_with(".tar.xz") {
        &fname[..fname.len() - 7]
    } else {
        p.file_stem().and_then(|s| s.to_str()).unwrap_or("extracted")
    };
    let dest = p
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join(stem);
    let _ = std::fs::create_dir_all(&dest);
    std::process::Command::new("tar")
        .arg("-xf")
        .arg(&p)
        .arg("-C")
        .arg(&dest)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn trigger_power_action(action: &str) {
    match action {
        "sleep" => {
            let _ = std::process::Command::new("rundll32.exe")
                .args(["powrprof.dll,SetSuspendState", "0,1,0"])
                .spawn();
        }
        "shutdown" => {
            let _ = std::process::Command::new("shutdown")
                .args(["/s", "/t", "60", "/c", "CloudBridge completed all queued downloads."])
                .spawn();
        }
        _ => {}
    }
}

#[cfg(not(target_os = "windows"))]
fn trigger_power_action(_action: &str) {}

async fn api_grab_links(Json(req): Json<GrabLinksReq>) -> Json<serde_json::Value> {
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for token in req.text.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}')
    }) {
        let trimmed = token.trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!'));
        if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            && trimmed.len() > 10
            && seen.insert(trimmed.to_string())
        {
            let name = guess_name_from_url(trimmed);
            let category = classify_category(&name, None);
            items.push(serde_json::json!({
                "url": trimmed,
                "name": name,
                "category": category,
            }));
        }
    }
    Json(serde_json::json!({ "ok": true, "links": items }))
}

async fn api_fetch_metalink(
    State(state): State<UiState>,
    Json(req): Json<MetalinkReq>,
) -> impl IntoResponse {
    let src = req.source.trim();
    if src.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "Provide a Metalink URL or XML" })),
        );
    }
    let xml = if src.starts_with("http://") || src.starts_with("https://") {
        let client = http_client(&state).await;
        match client.get(src).send().await {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(t) => t,
                Err(e) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                    );
                }
            },
            Ok(resp) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({ "ok": false, "error": format!("HTTP {}", resp.status()) })),
                );
            }
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                );
            }
        }
    } else {
        src.to_string()
    };

    let entries = crate::metalink::parse_metalink(&xml);
    if entries.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "No valid <file> entries found in Metalink" })),
        );
    }

    let mut added = 0usize;
    let mut duplicates = 0usize;
    for entry in entries {
        let primary = entry.urls[0].clone();
        let mirrors: Vec<String> = entry.urls.into_iter().skip(1).collect();
        let sub = DirectFetchReq {
            url: primary,
            output_name: Some(entry.file_name),
            concurrency: req.concurrency,
            auto_tune: req.auto_tune,
            mirrors,
            expected_sha256: entry.sha256,
            headers: None,
            scheduled: req.scheduled,
            confirm: Some(false),
            speed_limit_mbps: None,
            source: Some("cloud".to_string()),
        };
        let (_st, json) = handle_add_direct(state.clone(), sub, "cloud").await;
        if json.0.get("duplicate").and_then(|v| v.as_bool()).unwrap_or(false) {
            duplicates += 1;
        } else if json.0.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            added += 1;
        }
    }
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true, "added": added, "duplicates": duplicates })),
    )
}

async fn api_fetch_batch(
    State(state): State<UiState>,
    Json(req): Json<BatchFetchReq>,
) -> impl IntoResponse {
    let mut added = 0usize;
    let mut duplicates = 0usize;
    for raw in req.urls {
        let u = raw.trim().to_string();
        if !u.starts_with("http://") && !u.starts_with("https://") {
            continue;
        }
        let sub = DirectFetchReq {
            url: u,
            output_name: None,
            concurrency: req.concurrency,
            auto_tune: req.auto_tune,
            mirrors: Vec::new(),
            expected_sha256: None,
            headers: None,
            scheduled: req.scheduled,
            confirm: Some(false),
            speed_limit_mbps: None,
            source: Some("app".to_string()),
        };
        let (_st, json) = handle_add_direct(state.clone(), sub, "app").await;
        if json.0.get("duplicate").and_then(|v| v.as_bool()).unwrap_or(false) {
            duplicates += 1;
        } else if json.0.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            added += 1;
        }
    }
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true, "added": added, "duplicates": duplicates })),
    )
}

async fn api_job_limit(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Json(req): Json<JobLimitReq>,
) -> impl IntoResponse {
    let safe = if req.speed_limit_mbps.is_finite() && req.speed_limit_mbps > 0.0 {
        req.speed_limit_mbps.min(10000.0)
    } else {
        0.0
    };
    let found = {
        let mut list = state.jobs.write().await;
        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
            j.speed_limit_mbps = safe;
            true
        } else {
            false
        }
    };
    if !found {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    }
    let mut map = state.per_job_limiters.write().await;
    if let Some(lim) = map.get(&id) {
        lim.set_limit_mbps(safe);
    } else {
        map.insert(id, SpeedLimiter::new(safe));
    }
    drop(map);
    persist_jobs(&state).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "speed_limit_mbps": safe })),
    )
}

async fn api_job_update_url(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateUrlReq>,
) -> impl IntoResponse {
    let new_url = req.url.trim().to_string();
    if !new_url.starts_with("http://")
        && !new_url.starts_with("https://")
        && !new_url.starts_with("ftp://")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "Enter a valid http/https/ftp URL" })),
        );
    }
    if (crate::hls::is_hls_url(&new_url) || crate::dash::is_dash_url(&new_url))
        && crate::hls::is_restricted_host(&new_url)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "ok": false,
                "error": "This domain is excluded from CloudBridge HLS downloads."
            })),
        );
    }
    let redacted_new = crate::ftp::redact_url_credentials(&new_url);
    let maybe_job = {
        let mut list = state.jobs.write().await;
        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
            j.target = redacted_new.clone();
            j.message = "Download link refreshed".to_string();
            Some(j.clone())
        } else {
            None
        }
    };
    if let Some(ref j) = maybe_job {
        if crate::ftp::is_ftp_url(&new_url) && new_url != redacted_new {
            state.secret_urls.write().await.insert(j.id.clone(), new_url.clone());
        } else {
            state.secret_urls.write().await.remove(&j.id);
        }
    }
    let Some(job) = maybe_job else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    };
    let state_path = PathBuf::from(format!("{}.cbstate.json", job.save_path));
    if state_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&state_path) {
            if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("url".to_string(), serde_json::Value::String(new_url.clone()));
                    if let Ok(updated) = serde_json::to_string(&val) {
                        let _ = write_atomic(&state_path, updated.as_bytes());
                    }
                }
            }
        }
    }
    persist_jobs(&state).await;

    if req.resume.unwrap_or(true) && job.kind == "direct" && job.status != "running" {
        let headers = state
            .session_headers
            .read()
            .await
            .get(&job.id)
            .cloned()
            .unwrap_or_default();
        spawn_direct_job(
            state,
            job.id,
            new_url,
            Some(job.file_name),
            job.concurrency.clamp(1, 32),
            job.auto_tune,
            job.mirrors,
            job.expected_sha256,
            headers,
            job.source,
        )
        .await;
    }

    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn api_jobs_pause_all(State(state): State<UiState>) -> impl IntoResponse {
    let mut paused = 0usize;
    let handles = state.handles.read().await;
    for h in handles.values() {
        h.paused.store(true, Ordering::Relaxed);
        paused += 1;
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "paused": paused })))
}

async fn api_jobs_resume_all(State(state): State<UiState>) -> impl IntoResponse {
    let cfg = state.cfg.read().await.clone();
    let max_active = cfg.max_active_downloads.max(1);
    let (running, mut candidates): (usize, Vec<TrackedJob>) = {
        let list = state.jobs.read().await;
        let run = list.iter().filter(|j| j.status == "running").count();
        let cands = list
            .iter()
            .filter(|j| j.kind == "direct" && (j.status == "paused" || j.status == "failed" || j.status == "queued"))
            .cloned()
            .collect();
        (run, cands)
    };
    candidates.sort_by_key(|j| match j.priority.as_str() {
        "high" => 0u8,
        "low" => 2u8,
        _ => 1u8,
    });
    let mut slots = max_active.saturating_sub(running);
    let mut resumed = 0usize;
    for job in candidates {
        if slots == 0 {
            break;
        }
        let headers = state
            .session_headers
            .read()
            .await
            .get(&job.id)
            .cloned()
            .unwrap_or_default();
        let full_url = state
            .secret_urls
            .read()
            .await
            .get(&job.id)
            .cloned()
            .unwrap_or(job.target);
        spawn_direct_job(
            state.clone(),
            job.id,
            full_url,
            Some(job.file_name),
            job.concurrency.clamp(1, 32),
            job.auto_tune,
            job.mirrors,
            job.expected_sha256,
            headers,
            job.source,
        )
        .await;
        slots = slots.saturating_sub(1);
        resumed += 1;
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "resumed": resumed })))
}

async fn api_jobs_clear_completed(
    State(state): State<UiState>,
    body: Option<Json<ClearCompletedReq>>,
) -> impl IntoResponse {
    let delete_files = body.map(|b| b.delete_files).unwrap_or(false);
    let (removed, files_to_delete) = {
        let mut jobs = state.jobs.write().await;
        let before = jobs.len();
        let paths: Vec<String> = if delete_files {
            jobs.iter()
                .filter(|j| j.status == "completed" || j.status == "cancelled")
                .map(|j| j.save_path.clone())
                .collect()
        } else {
            Vec::new()
        };
        jobs.retain(|j| j.status != "completed" && j.status != "cancelled");
        (before.saturating_sub(jobs.len()), paths)
    };
    let mut deleted_files = 0usize;
    for sp in files_to_delete {
        let p = PathBuf::from(&sp);
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            deleted_files += 1;
        }
    }
    persist_jobs(&state).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "removed": removed, "deleted_files": deleted_files })),
    )
}

async fn api_jobs_clear_all(
    State(state): State<UiState>,
    body: Option<Json<ClearCompletedReq>>,
) -> impl IntoResponse {
    let delete_files = body.map(|b| b.delete_files).unwrap_or(false);
    let all_ids: Vec<String> = {
        let list = state.jobs.read().await;
        list.iter().map(|j| j.id.clone()).collect()
    };
    {
        let handles = state.handles.read().await;
        for id in &all_ids {
            if let Some(h) = handles.get(id) {
                h.cancelled.store(true, Ordering::Relaxed);
            }
        }
    }
    let paths: Vec<String> = {
        let mut jobs = state.jobs.write().await;
        let p = if delete_files {
            jobs.iter().map(|j| j.save_path.clone()).collect()
        } else {
            Vec::new()
        };
        jobs.clear();
        p
    };
    state.session_headers.write().await.clear();
    state.secret_urls.write().await.clear();
    state.per_job_limiters.write().await.clear();
    let mut deleted_files = 0usize;
    for sp in paths {
        let p = PathBuf::from(&sp);
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            deleted_files += 1;
        }
        let _ = std::fs::remove_file(format!("{}.part", sp));
        let _ = std::fs::remove_file(format!("{}.cbstate.json", sp));
    }
    persist_jobs(&state).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "removed": all_ids.len(), "deleted_files": deleted_files })),
    )
}

async fn api_jobs_bulk(
    State(state): State<UiState>,
    Json(req): Json<BulkJobsReq>,
) -> impl IntoResponse {
    let mut affected = 0usize;
    let mut deleted_files = 0usize;
    match req.action.as_str() {
        "pause" => {
            let handles = state.handles.read().await;
            for id in &req.ids {
                if let Some(h) = handles.get(id) {
                    h.paused.store(true, Ordering::Relaxed);
                    affected += 1;
                }
            }
        }
        "resume" => {
            for id in &req.ids {
                let maybe_job = {
                    let list = state.jobs.read().await;
                    list.iter().find(|j| j.id == *id).cloned()
                };
                if let Some(job) = maybe_job {
                    if job.kind == "direct" && job.status != "running" && job.status != "completed" {
                        let headers = state
                            .session_headers
                            .read()
                            .await
                            .get(&job.id)
                            .cloned()
                            .unwrap_or_default();
                        let full_url = state
                            .secret_urls
                            .read()
                            .await
                            .get(&job.id)
                            .cloned()
                            .unwrap_or(job.target);
                        spawn_direct_job(
                            state.clone(),
                            job.id,
                            full_url,
                            Some(job.file_name),
                            job.concurrency.clamp(1, 32),
                            job.auto_tune,
                            job.mirrors,
                            job.expected_sha256,
                            headers,
                            job.source,
                        )
                        .await;
                        affected += 1;
                    }
                }
            }
        }
        "delete" => {
            {
                let handles = state.handles.read().await;
                for id in &req.ids {
                    if let Some(h) = handles.get(id) {
                        h.cancelled.store(true, Ordering::Relaxed);
                    }
                }
            }
            let id_set: std::collections::HashSet<&str> =
                req.ids.iter().map(String::as_str).collect();
            let paths: Vec<String> = {
                let mut jobs = state.jobs.write().await;
                let before = jobs.len();
                let p = if req.delete_files {
                    jobs.iter()
                        .filter(|j| id_set.contains(j.id.as_str()))
                        .map(|j| j.save_path.clone())
                        .collect()
                } else {
                    Vec::new()
                };
                jobs.retain(|j| !id_set.contains(j.id.as_str()));
                affected = before.saturating_sub(jobs.len());
                p
            };
            {
                let mut sh = state.session_headers.write().await;
                let mut su = state.secret_urls.write().await;
                let mut lims = state.per_job_limiters.write().await;
                for id in &req.ids {
                    sh.remove(id);
                    su.remove(id);
                    lims.remove(id);
                }
            }
            for sp in paths {
                let p = PathBuf::from(&sp);
                if p.is_file() && std::fs::remove_file(&p).is_ok() {
                    deleted_files += 1;
                }
                let _ = std::fs::remove_file(format!("{}.part", sp));
                let _ = std::fs::remove_file(format!("{}.cbstate.json", sp));
            }
            persist_jobs(&state).await;
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "error": "unknown bulk action" })),
            );
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "affected": affected, "deleted_files": deleted_files })),
    )
}

async fn api_job_open_folder(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let dl_dir = state.cfg.read().await.download_dir.clone();
    let save_path = {
        let list = state.jobs.read().await;
        list.iter().find(|j| j.id == id).map(|j| j.save_path.clone())
    };
    let target = save_path.unwrap_or_else(|| dl_dir.display().to_string());
    let p = PathBuf::from(&target);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let part = PathBuf::from(format!("{}.part", target));
        let select_target = if p.is_file() {
            Some(&p)
        } else if part.is_file() {
            Some(&part)
        } else {
            None
        };
        if let Some(file) = select_target {
            // Pass unquoted `/select,` with ONLY the path quoted so Explorer handles spaces
            // instead of falling back to the Documents folder.
            let norm = file
                .display()
                .to_string()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_string();
            let _ = std::process::Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{}\"", norm))
                .spawn();
        } else {
            let folder = if p.is_dir() {
                p.clone()
            } else if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
                parent.to_path_buf()
            } else {
                let _ = std::fs::create_dir_all(&dl_dir);
                dl_dir.clone()
            };
            let norm = folder
                .display()
                .to_string()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_string();
            let _ = std::process::Command::new("explorer.exe")
                .raw_arg(format!("\"{}\"", norm))
                .spawn();
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = open::that(&dl_dir);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn api_open_downloads(State(state): State<UiState>) -> impl IntoResponse {
    let dl_dir = state.cfg.read().await.download_dir.clone();
    let _ = std::fs::create_dir_all(&dl_dir);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let norm = dl_dir
            .display()
            .to_string()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_string();
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(format!("\"{}\"", norm))
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = open::that(&dl_dir);
    }
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn api_cloud_submit(
    State(state): State<UiState>,
    Json(req): Json<CloudSubmitReq>,
) -> impl IntoResponse {
    let src_url = req.source_url.trim().to_string();
    if !src_url.starts_with("http://") && !src_url.starts_with("https://") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "Enter a valid http/https URL" })),
        );
    }
    let cfg = state.cfg.read().await.clone();
    let job = CloudJobRequest {
        source_url: src_url,
        output_name: req.output_name.filter(|s| !s.trim().is_empty()),
        chunk_size_mb: req.chunk_size_mb.unwrap_or(16),
        zstd_level: req.zstd_level.unwrap_or(6),
        extract_subpath: req.extract_subpath.filter(|s| !s.trim().is_empty()),
    };
    let client = http_client(&state).await;
    match submit_github_job(&client, &cfg, &job).await {
        Ok(url) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "actions_url": url })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_cloud_jobs(State(state): State<UiState>) -> Json<serde_json::Value> {
    let cfg = state.cfg.read().await.clone();
    let client = http_client(&state).await;
    let runs = list_github_runs(&client, &cfg).await.ok();
    let releases = list_github_releases(&client, &cfg).await.ok();
    Json(serde_json::json!({
        "runs": runs.unwrap_or_default(),
        "releases": releases.unwrap_or_default(),
    }))
}

async fn api_check_update(State(state): State<UiState>) -> impl IntoResponse {
    let current = env!("CARGO_PKG_VERSION");
    let client = http_client(&state).await;
    let url = "https://api.github.com/repos/avinashdet-debug/cloudbridge/releases/latest";
    match client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                let tag = json.get("tag_name").and_then(|v| v.as_str()).unwrap_or("").trim();
                let latest = tag.trim_start_matches('v');
                let html_url = json
                    .get("html_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("https://github.com/avinashdet-debug/cloudbridge/releases");
                let update_available = !latest.is_empty() && is_newer_version(latest, current);
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "ok": true,
                        "current": current,
                        "latest": latest,
                        "update_available": update_available,
                        "url": html_url,
                    })),
                );
            }
            (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": "Invalid update response" })),
            )
        }
        Ok(resp) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": format!("GitHub HTTP {}", resp.status()) })),
        ),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u32> {
        s.split('.').filter_map(|p| p.parse::<u32>().ok()).collect()
    };
    let l = parse(latest);
    let c = parse(current);
    for i in 0..3 {
        let lv = *l.get(i).unwrap_or(&0);
        let cv = *c.get(i).unwrap_or(&0);
        if lv != cv {
            return lv > cv;
        }
    }
    false
}

async fn api_grab_page(
    State(state): State<UiState>,
    Json(req): Json<GrabPageReq>,
) -> impl IntoResponse {
    let target = req.url.trim();
    if !target.starts_with("http://") && !target.starts_with("https://") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "Enter a valid http/https webpage URL" })),
        );
    }
    let client = http_client(&state).await;
    let resp = match client
        .get(target)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": format!("Page returned HTTP {}", r.status()) })),
            );
        }
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            );
        }
    };
    let html = match resp.text().await {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            );
        }
    };
    let mut links = crate::spider::extract_page_links(target, &html, req.ext_filter.as_deref());
    let mut pages_scanned = 1usize;
    let depth = req.crawl_depth.unwrap_or(1).clamp(1, 2);
    if depth == 2 {
        let base_host = url::Url::parse(target)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()));
        let subpages = crate::spider::extract_same_origin_subpages(target, &html, 8);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        let mut seen: std::collections::HashSet<String> =
            links.iter().map(|l| l.url.clone()).collect();
        for sub in subpages {
            if links.len() >= 300 || std::time::Instant::now() >= deadline {
                break;
            }
            if let Ok(r) = client
                .get(&sub)
                .timeout(std::time::Duration::from_secs(4))
                .send()
                .await
            {
                if !r.status().is_success() {
                    continue;
                }
                // Refuse redirects that escape the original host.
                let final_host = r.url().host_str().map(|s| s.to_ascii_lowercase());
                if final_host != base_host {
                    continue;
                }
                let final_url = r.url().to_string();
                if let Ok(sub_html) = r.text().await {
                    pages_scanned += 1;
                    for item in crate::spider::extract_page_links(
                        &final_url,
                        &sub_html,
                        req.ext_filter.as_deref(),
                    ) {
                        if seen.insert(item.url.clone()) {
                            links.push(item);
                            if links.len() >= 300 {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "links": links, "pages_scanned": pages_scanned })),
    )
}

fn spawn_clipboard_watcher(state: UiState) {
    tokio::spawn(async move {
        let mut last_seq = crate::clipboard::sequence_number();
        let mut last_url = String::new();
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(750));
        loop {
            tick.tick().await;
            let enabled = state.cfg.read().await.clipboard_watch;
            if !enabled {
                last_seq = crate::clipboard::sequence_number();
                continue;
            }
            let seq = crate::clipboard::sequence_number();
            if seq == 0 || seq == last_seq {
                continue;
            }
            last_seq = seq;
            let Some(text) = crate::clipboard::read_text() else {
                continue;
            };
            let Some(dl_url) = crate::clipboard::looks_like_download_url(&text) else {
                continue;
            };
            if dl_url == last_url {
                continue;
            }
            last_url = dl_url.clone();
            let req = DirectFetchReq {
                url: dl_url,
                output_name: None,
                concurrency: None,
                auto_tune: Some(true),
                mirrors: Vec::new(),
                expected_sha256: None,
                headers: None,
                scheduled: Some(false),
                confirm: Some(true),
                speed_limit_mbps: None,
                source: Some("clipboard".to_string()),
            };
            let _ = api_extension_add(State(state.clone()), Json(req)).await;
        }
    });
}

async fn api_job_priority(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Json(req): Json<JobPriorityReq>,
) -> impl IntoResponse {
    let prio = match req.priority.trim().to_ascii_lowercase().as_str() {
        "high" => "high",
        "low" => "low",
        _ => "normal",
    };
    let found = {
        let mut list = state.jobs.write().await;
        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
            j.priority = prio.to_string();
            true
        } else {
            false
        }
    };
    if !found {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    }
    persist_jobs(&state).await;
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "priority": prio })))
}

async fn api_job_convert(
    State(state): State<UiState>,
    Path(id): Path<String>,
    Json(req): Json<JobConvertReq>,
) -> impl IntoResponse {
    let save_path = {
        let list = state.jobs.read().await;
        list.iter().find(|j| j.id == id).map(|j| j.save_path.clone())
    };
    let Some(sp) = save_path else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    };
    let fmt = req.format.clone();
    let res = tokio::task::spawn_blocking(move || {
        crate::postprocess::convert_media(std::path::Path::new(&sp), &fmt)
    })
    .await;
    match res {
        Ok(Ok(out_path)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "output_path": out_path.display().to_string(),
                "file_name": out_path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
            })),
        ),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_job_scan(
    State(state): State<UiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let scanner = state.cfg.read().await.av_scanner_path.clone();
    let save_path = {
        let list = state.jobs.read().await;
        list.iter().find(|j| j.id == id).map(|j| j.save_path.clone())
    };
    let Some(sp) = save_path else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "job not found" })),
        );
    };
    let outcome = tokio::task::spawn_blocking(move || {
        crate::postprocess::scan_file(std::path::Path::new(&sp), &scanner)
    })
    .await
    .unwrap_or_else(|e| crate::postprocess::ScanOutcome::Skipped(e.to_string()));
    let (status_str, detail) = match outcome {
        crate::postprocess::ScanOutcome::Clean => ("clean", "No threats detected"),
        crate::postprocess::ScanOutcome::ThreatFound => ("threat", "Threat detected! Review file immediately."),
        crate::postprocess::ScanOutcome::Skipped(_) => ("skipped", "Scanner unavailable or skipped"),
    };
    {
        let mut list = state.jobs.write().await;
        if let Some(j) = list.iter_mut().find(|j| j.id == id) {
            j.scan_status = status_str.to_string();
        }
    }
    persist_jobs(&state).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "scan_status": status_str, "message": detail })),
    )
}

async fn find_content_duplicate(
    state: &UiState,
    etag: Option<&str>,
    total_size: u64,
) -> Option<String> {
    let tag = etag?.trim();
    if tag.is_empty() || total_size == 0 {
        return None;
    }
    let list = state.jobs.read().await;
    list.iter()
        .find(|j| {
            j.status == "completed"
                && j.total_bytes == total_size
                && j.etag.as_deref() == Some(tag)
                && PathBuf::from(&j.save_path).is_file()
        })
        .map(|j| j.file_name.clone())
}

async fn api_profiles(State(state): State<UiState>) -> Json<serde_json::Value> {
    let guard = state.host_profiles.read().await;
    let mut entries: Vec<_> = guard
        .hosts
        .iter()
        .map(|(host, p)| {
            serde_json::json!({
                "host": host,
                "best_threads": p.best_threads,
                "avg_mbps": p.avg_mbps,
                "samples": p.samples,
                "last_updated": p.last_updated,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        let sa = a.get("samples").and_then(|v| v.as_u64()).unwrap_or(0);
        let sb = b.get("samples").and_then(|v| v.as_u64()).unwrap_or(0);
        sb.cmp(&sa)
    });
    entries.truncate(50);
    Json(serde_json::json!({
        "ok": true,
        "count": guard.hosts.len(),
        "profiles": entries,
    }))
}

async fn entry_name_log(state: &UiState, pid: &str) -> String {
    state
        .pending
        .read()
        .await
        .get(pid)
        .map(|p| p.file_name.clone())
        .unwrap_or_else(|| "download".to_string())
}

async fn api_install_ffmpeg() -> impl IntoResponse {
    if crate::postprocess::find_ffmpeg().is_some() {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "already_installed": true,
                "message": "FFmpeg is already installed."
            })),
        );
    }
    #[cfg(target_os = "windows")]
    {
        match std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NoExit",
                "-Command",
                "winget install --id Gyan.FFmpeg -e --accept-source-agreements --accept-package-agreements",
            ])
            .spawn()
        {
            Ok(_) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "message": "Opened PowerShell to install optional FFmpeg via winget. Restart CloudBridge once done."
                })),
            ),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            ),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "Install ffmpeg via your OS package manager (e.g. apt install ffmpeg or brew install ffmpeg)."
            })),
        )
    }
}

async fn api_apply_update(State(state): State<UiState>) -> impl IntoResponse {
    let client = http_client(&state).await;
    let api_url = "https://api.github.com/repos/avinashdet-debug/cloudbridge/releases/latest";
    let release: serde_json::Value = match client
        .get(api_url)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json().await {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                );
            }
        },
        Ok(r) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": format!("GitHub HTTP {}", r.status()) })),
            );
        }
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            );
        }
    };

    let tag = release.get("tag_name").and_then(|v| v.as_str()).unwrap_or("").trim();
    let latest = tag.trim_start_matches('v');
    let current = env!("CARGO_PKG_VERSION");
    if latest.is_empty() || !is_newer_version(latest, current) {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "updated": false,
                "message": format!("Already up to date (v{}).", current),
            })),
        );
    }

    let Some(assets) = release.get("assets").and_then(|v| v.as_array()) else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": "Release contains no assets." })),
        );
    };

    let Some(exe_asset) = assets.iter().find(|a| {
        let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        name.starts_with("CloudBridge-Setup-v") && name.ends_with(".exe")
    }) else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": "Windows installer asset not found in latest release." })),
        );
    };

    let exe_name = sanitize_filename(exe_asset.get("name").and_then(|v| v.as_str()).unwrap_or(""));
    let exe_url = exe_asset
        .get("browser_download_url")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !exe_url.starts_with("https://github.com/avinashdet-debug/cloudbridge/releases/") {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": "Unexpected installer download host." })),
        );
    }

    // Strict SHA-256 verification: require digest field or SHA256SUMS-windows.txt match.
    let mut expected_sha: Option<String> = exe_asset
        .get("digest")
        .and_then(|v| v.as_str())
        .and_then(|s| s.strip_prefix("sha256:"))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| crate::manifest::is_valid_sha256(s));

    if expected_sha.is_none() {
        if let Some(sums_asset) = assets.iter().find(|a| {
            a.get("name").and_then(|v| v.as_str()) == Some("SHA256SUMS-windows.txt")
        }) {
            if let Some(sums_url) = sums_asset
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .filter(|u| u.starts_with("https://github.com/avinashdet-debug/cloudbridge/releases/"))
            {
                if let Ok(resp) = client
                    .get(sums_url)
                    .timeout(std::time::Duration::from_secs(12))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(text) = resp.text().await {
                            for line in text.lines() {
                                let parts: Vec<&str> = line.split_whitespace().collect();
                                if parts.len() >= 2
                                    && parts[1].trim_start_matches('*') == exe_name
                                    && crate::manifest::is_valid_sha256(parts[0])
                                {
                                    expected_sha = Some(parts[0].to_ascii_lowercase());
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let Some(expected_hash) = expected_sha else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "ok": false,
                "error": "Refusing unverified update: no SHA-256 checksum published for this installer."
            })),
        );
    };

    let bytes = match client
        .get(exe_url)
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.bytes().await {
            Ok(b) => b,
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
                );
            }
        },
        Ok(r) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": format!("Installer download HTTP {}", r.status()) })),
            );
        }
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            );
        }
    };

    let dest = std::env::temp_dir().join(&exe_name);
    if let Err(e) = std::fs::write(&dest, &bytes) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        );
    }

    let actual_hash = match sha256_file(&dest) {
        Ok((h, _)) => h.to_ascii_lowercase(),
        Err(e) => {
            let _ = std::fs::remove_file(&dest);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            );
        }
    };

    if actual_hash != expected_hash {
        let _ = std::fs::remove_file(&dest);
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "ok": false,
                "error": "Installer SHA-256 verification FAILED! File deleted."
            })),
        );
    }

    #[cfg(target_os = "windows")]
    {
        if let Err(e) = std::process::Command::new(&dest)
            .args(["/VERYSILENT", "/NORESTART"])
            .spawn()
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
            );
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "updated": true,
            "version": latest,
            "sha256": actual_hash,
            "path": dest.display().to_string(),
            "message": format!("Verified SHA-256 and launched CloudBridge v{} installer!", latest),
        })),
    )
}
