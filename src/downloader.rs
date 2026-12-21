use crate::cache::ChunkCache;
use crate::manifest::{
    format_bytes, is_safe_rel_filename, is_valid_sha256, percent_decode, sanitize_filename,
    sha256_bytes, sha256_file, ChunkManifest,
};
use crate::pack::unpack_manifest;
use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, COOKIE, RANGE,
    REFERER, USER_AGENT,
};
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

#[cfg(target_os = "windows")]
use std::os::windows::fs::FileExt;
#[cfg(unix)]
use std::os::unix::fs::FileExt;

pub const PAUSED_SENTINEL: &str = "__CLOUDBRIDGE_PAUSED__";
pub const CANCELLED_SENTINEL: &str = "__CLOUDBRIDGE_CANCELLED__";
const MIN_SPLIT_BYTES: u64 = 2 * 1024 * 1024;
const MIN_PARALLEL_FILE_BYTES: u64 = 1024 * 1024;
const AUTO_HASH_MAX_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestHeaders {
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub cookie: Option<String>,
}

impl RequestHeaders {
    pub fn apply(&self, mut req: RequestBuilder) -> RequestBuilder {
        let mut map = HeaderMap::new();
        if let Some(ref r) = self.referer {
            let s = r.trim();
            if !s.is_empty() {
                if let Ok(v) = HeaderValue::from_str(s) {
                    map.insert(REFERER, v);
                }
            }
        }
        if let Some(ref ua) = self.user_agent {
            let s = ua.trim();
            if !s.is_empty() {
                if let Ok(v) = HeaderValue::from_str(s) {
                    map.insert(USER_AGENT, v);
                }
            }
        }
        if let Some(ref c) = self.cookie {
            let s = c.trim();
            if !s.is_empty() {
                if let Ok(v) = HeaderValue::from_str(s) {
                    map.insert(COOKIE, v);
                }
            }
        }
        if !map.is_empty() {
            req = req.headers(map);
        }
        req
    }
}

/// Shared cooperative token-bucket bandwidth limiter (bytes/sec; 0 = unlimited).
#[derive(Debug)]
pub struct SpeedLimiter {
    limit_bps: AtomicU64,
    qos_factor_pct: AtomicUsize, // 35..=100 (100 = full speed)
    window_start: Mutex<(Instant, u64)>,
}

impl SpeedLimiter {
    pub fn new(limit_mbps: f64) -> Arc<Self> {
        let bps = if limit_mbps > 0.0 && limit_mbps.is_finite() {
            ((limit_mbps * 1_000_000.0) / 8.0) as u64
        } else {
            0
        };
        Arc::new(Self {
            limit_bps: AtomicU64::new(bps),
            qos_factor_pct: AtomicUsize::new(100),
            window_start: Mutex::new((Instant::now(), 0)),
        })
    }

    pub fn set_limit_mbps(&self, limit_mbps: f64) {
        let bps = if limit_mbps > 0.0 && limit_mbps.is_finite() {
            ((limit_mbps * 1_000_000.0) / 8.0) as u64
        } else {
            0
        };
        self.limit_bps.store(bps, Ordering::Relaxed);
    }

    pub fn set_qos_factor(&self, factor: f64) {
        let pct = (factor.clamp(0.35, 1.0) * 100.0).round() as usize;
        self.qos_factor_pct.store(pct, Ordering::Relaxed);
    }

    pub async fn throttle(&self, bytes: u64, progress: Option<&ProgressHandle>) -> bool {
        let raw_bps = self.limit_bps.load(Ordering::Relaxed);
        let qos_pct = self.qos_factor_pct.load(Ordering::Relaxed).clamp(35, 100);
        if bytes == 0 || (raw_bps == 0 && qos_pct >= 100) {
            return true;
        }
        // Soft cooperative duty-cycle easing when unlimited bandwidth + QoS active.
        if raw_bps == 0 && qos_pct < 100 {
            let yield_ms = ((100 - qos_pct) as u64 / 3).clamp(4, 24);
            return interruptible_sleep(Duration::from_millis(yield_ms), progress).await;
        }
        let bps = (raw_bps.saturating_mul(qos_pct as u64)) / 100;
        let sleep_dur = {
            let mut guard = self.window_start.lock().await;
            let elapsed = guard.0.elapsed();
            if elapsed >= Duration::from_secs(1) {
                guard.0 = Instant::now();
                guard.1 = bytes;
                None
            } else {
                guard.1 = guard.1.saturating_add(bytes);
                let allowed_now = (bps as f64 * elapsed.as_secs_f64().max(0.01)) as u64;
                if guard.1 > allowed_now {
                    let excess = guard.1 - allowed_now;
                    let secs = (excess as f64 / bps as f64).min(0.6);
                    Some(Duration::from_secs_f64(secs))
                } else {
                    None
                }
            }
        };
        if let Some(d) = sleep_dur {
            return interruptible_sleep(d, progress).await;
        }
        true
    }
}

async fn interruptible_sleep(total: Duration, progress: Option<&ProgressHandle>) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if let Some(p) = progress {
            if p.is_paused() || p.is_cancelled() {
                return false;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let step = (deadline - now).min(Duration::from_millis(120));
        tokio::time::sleep(step).await;
    }
}

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub concurrency: usize,
    pub auto_tune: bool,
    pub max_retries: u32,
    pub retry_backoff_secs: u64,
    pub lan_peer_url: Option<String>,
    pub output_name: Option<String>,
    pub mirrors: Vec<String>,
    pub headers: RequestHeaders,
    pub expected_sha256: Option<String>,
    pub limiter: Option<Arc<SpeedLimiter>>,
    pub job_limiter: Option<Arc<SpeedLimiter>>,
    pub auto_rename_on_conflict: bool,
    pub initial_threads_hint: Option<usize>,
    pub auto_mirrors: bool,
    pub tail_hedging: bool,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            concurrency: 16,
            auto_tune: true,
            max_retries: 20,
            retry_backoff_secs: 2,
            lan_peer_url: None,
            output_name: None,
            mirrors: Vec::new(),
            headers: RequestHeaders::default(),
            expected_sha256: None,
            limiter: None,
            job_limiter: None,
            auto_rename_on_conflict: false,
            initial_threads_hint: None,
            auto_mirrors: true,
            tail_hedging: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadReport {
    pub output_path: String,
    pub file_name: String,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub chunks_total: usize,
    pub chunks_from_cache: usize,
    pub chunks_from_lan: usize,
    pub chunks_from_cloud: usize,
    pub elapsed_secs: f64,
    pub effective_mbps: f64,
    pub used_parallel_ranges: bool,
    pub sha256: Option<String>,
    pub hash_status: String, // "verified" | "mismatch" | "computed" | "skipped"
    #[serde(default)]
    pub etag: Option<String>,
    pub tuning_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSlice {
    id: usize,
    start: u64,
    end: u64,
    cursor: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RangeState {
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default)]
    etag: Option<String>,
    url: String,
    total_size: u64,
    slices: Vec<PersistedSlice>,
}

impl RangeState {
    fn covers_file(&self, size: u64) -> bool {
        let mut ordered: Vec<_> = self.slices.iter().collect();
        ordered.sort_unstable_by_key(|slice| slice.start);
        let mut next = 0;
        for slice in ordered {
            if slice.start != next || slice.end < next || slice.end >= size
                || !(next..=slice.end + 1).contains(&slice.cursor)
            {
                return false;
            }
            next = slice.end + 1;
        }
        size > 0 && next == size
    }
}

struct ActiveSlice {
    id: usize,
    start: u64,
    end: AtomicU64,
    cursor: AtomicU64,
    status: RwLock<String>,
    retries: AtomicUsize,
    speed_bps: AtomicU64,
    hedged: AtomicBool,
    write_lock: Mutex<()>,
}

impl ActiveSlice {
    fn new(id: usize, start: u64, end: u64, cursor: u64) -> Arc<Self> {
        let done = cursor > end;
        Arc::new(Self {
            id,
            start,
            end: AtomicU64::new(end),
            cursor: AtomicU64::new(cursor),
            status: RwLock::new(if done {
                "done".to_string()
            } else {
                "pending".to_string()
            }),
            retries: AtomicUsize::new(0),
            speed_bps: AtomicU64::new(0),
            hedged: AtomicBool::new(false),
            write_lock: Mutex::new(()),
        })
    }

    fn set_status(&self, s: &str) {
        if let Ok(mut w) = self.status.write() {
            *w = s.to_string();
        }
    }

    fn get_status(&self) -> String {
        self.status.read().map(|s| s.clone()).unwrap_or_default()
    }

    fn is_done(&self) -> bool {
        self.cursor.load(Ordering::Acquire) > self.end.load(Ordering::Acquire)
    }

    fn remaining(&self) -> u64 {
        let cur = self.cursor.load(Ordering::Acquire);
        let end = self.end.load(Ordering::Acquire);
        if cur > end {
            0
        } else {
            end - cur + 1
        }
    }

    fn completed_bytes(&self) -> u64 {
        let end = self.end.load(Ordering::Acquire);
        let cur = self.cursor.load(Ordering::Acquire);
        let total = end.saturating_sub(self.start) + 1;
        cur.saturating_sub(self.start).min(total)
    }

    fn snapshot(&self) -> SegmentSnapshot {
        let end = self.end.load(Ordering::Acquire);
        let total = end.saturating_sub(self.start) + 1;
        let done = self.completed_bytes();
        let bps = self.speed_bps.load(Ordering::Relaxed);
        SegmentSnapshot {
            id: self.id,
            start: self.start,
            end,
            done,
            total,
            status: self.get_status(),
            retries: self.retries.load(Ordering::Relaxed) as u32,
            speed_mbps: (bps as f64 * 8.0) / 1_000_000.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentSnapshot {
    pub id: usize,
    pub start: u64,
    pub end: u64,
    pub done: u64,
    pub total: u64,
    pub status: String,
    pub retries: u32,
    #[serde(default)]
    pub speed_mbps: f64,
}

#[derive(Debug, Clone)]
pub struct ProgressHandle {
    pub total_bytes: Arc<AtomicU64>,
    pub done_bytes: Arc<AtomicU64>,
    pub chunks_done: Arc<AtomicUsize>,
    pub chunks_total: Arc<AtomicUsize>,
    pub multi_source: Arc<AtomicBool>,
    pub active_threads_target: Arc<AtomicUsize>,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    control: Arc<tokio::sync::Notify>,
    pub file_name: Arc<RwLock<String>>,
    pub save_path: Arc<RwLock<String>>,
    pub tuning_note: Arc<RwLock<String>>,
    pub resumable: Arc<AtomicBool>,
    pub segments: Arc<RwLock<Vec<SegmentSnapshot>>>,
}

impl Default for ProgressHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl ProgressHandle {
    pub fn new() -> Self {
        Self {
            total_bytes: Arc::new(AtomicU64::new(0)),
            done_bytes: Arc::new(AtomicU64::new(0)),
            chunks_done: Arc::new(AtomicUsize::new(0)),
            chunks_total: Arc::new(AtomicUsize::new(0)),
            multi_source: Arc::new(AtomicBool::new(false)),
            active_threads_target: Arc::new(AtomicUsize::new(4)),
            control: Arc::new(tokio::sync::Notify::new()),
            paused: Arc::new(AtomicBool::new(false)),
            cancelled: Arc::new(AtomicBool::new(false)),
            file_name: Arc::new(RwLock::new(String::new())),
            save_path: Arc::new(RwLock::new(String::new())),
            tuning_note: Arc::new(RwLock::new(String::new())),
            resumable: Arc::new(AtomicBool::new(true)),
            segments: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        self.control.notify_waiters();
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.control.notify_waiters();
    }

    // Register first so a pause between the flag check and await cannot be lost.
    async fn interrupted(handle: Option<&Self>) -> &'static str {
        let Some(handle) = handle else {
            return std::future::pending().await;
        };
        loop {
            let notified = handle.control.notified();
            if handle.is_cancelled() {
                return CANCELLED_SENTINEL;
            }
            if handle.is_paused() {
                return PAUSED_SENTINEL;
            }
            notified.await;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn set_tuning_note(&self, note: &str) {
        if let Ok(mut w) = self.tuning_note.write() {
            *w = note.to_string();
        }
    }

    pub fn set_segment_status(&self, id: usize, status: &str, done: Option<u64>, retries: Option<u32>) {
        if let Ok(mut segs) = self.segments.write() {
            if let Some(s) = segs.iter_mut().find(|s| s.id == id) {
                s.status = status.to_string();
                if let Some(d) = done {
                    s.done = d.min(s.total);
                }
                if let Some(r) = retries {
                    s.retries = r;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub url: String,
    pub file_name: String,
    pub total_size: Option<u64>,
    pub accept_ranges: bool,
    pub category: String,
    pub content_type: Option<String>,
    #[serde(default)]
    pub etag: Option<String>,
}

pub fn classify_category(file_name: &str, content_type: Option<&str>) -> String {
    let lower = file_name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    let ct = content_type.unwrap_or("").to_ascii_lowercase();

    if matches!(
        ext,
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" | "mp3" | "wav" | "flac" | "m4a" | "ogg" | "m3u8" | "mpd" | "ts" | "m4s"
    ) || ct.starts_with("video/")
        || ct.starts_with("audio/")
    {
        return "media".to_string();
    }
    if matches!(
        ext,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "iso" | "img"
    ) {
        return "archive".to_string();
    }
    if matches!(ext, "exe" | "msi" | "msix" | "dmg" | "deb" | "rpm" | "apk" | "appimage") {
        return "program".to_string();
    }
    if matches!(
        ext,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "json" | "epub"
    ) {
        return "document".to_string();
    }
    "other".to_string()
}

pub fn build_http_client() -> Result<Client> {
    build_http_client_with_proxy(None)
}

pub fn build_http_client_with_proxy(proxy_url: Option<&str>) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(concat!(
            "CloudBridge/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/avinashdet-debug/cloudbridge)"
        ))
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(60))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(20))
        .pool_max_idle_per_host(64);
    if let Some(raw) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        if !raw.starts_with("http://") && !raw.starts_with("https://") {
            anyhow::bail!("Proxy URL must start with http:// or https://");
        }
        builder = builder.proxy(reqwest::Proxy::all(raw).context("invalid proxy URL")?);
    }
    let client = builder.build().context("failed building HTTP client")?;
    Ok(client)
}

#[derive(Debug)]
struct ProbeInfo {
    hints: crate::mirrors::Hints,
    total_size: Option<u64>,
    accept_ranges: bool,
    suggested_name: Option<String>,
    content_type: Option<String>,
    etag: Option<String>,
}

fn clean_strong_etag(raw: &str) -> Option<String> {
    // Preserve the opaque tag exactly. Weak, unquoted and malformed values
    // cannot identify a representation for an If-Match range request.
    let tag = raw.trim().strip_prefix('"')?.strip_suffix('"')?;
    (!tag.is_empty() && tag.bytes().all(|b| b == 0x21 || (0x23..=0x7e).contains(&b)))
        .then(|| tag.to_owned())
}

// An ETag belongs to one resource. Never send the primary validator to a mirror.
fn download_request(req: RequestBuilder, etag: Option<&str>) -> RequestBuilder {
    let req = req.header(reqwest::header::ACCEPT_ENCODING, "identity");
    match etag {
        Some(tag) => req.header(reqwest::header::IF_MATCH, format!("\"{tag}\"")),
        None => req,
    }
}

fn check_version(response: &reqwest::Response, expected: Option<&str>) -> Result<()> {
    if let Some(expected) = expected {
        let changed = response.status().is_success()
            && response.headers().get(reqwest::header::ETAG).is_none_or(|value| {
                value.to_str().ok().and_then(clean_strong_etag).as_deref() != Some(expected)
            });
        anyhow::ensure!(
            !changed && response.status() != reqwest::StatusCode::PRECONDITION_FAILED,
            "The source file changed during download. Retry to fetch the new version."
        );
    }
    Ok(())
}

pub async fn probe_remote(
    client: &Client,
    url: &str,
    headers: &RequestHeaders,
) -> Result<ProbeResult> {
    let info = probe_url(client, url, headers).await?;
    let file_name = info
        .suggested_name
        .unwrap_or_else(|| "download.bin".to_string());
    let category = classify_category(&file_name, info.content_type.as_deref());
    Ok(ProbeResult {
        url: url.to_string(),
        file_name,
        total_size: info.total_size,
        accept_ranges: info.accept_ranges && (info.etag.is_some() || info.hints.digest.is_some()),
        category,
        content_type: info.content_type,
        etag: info.etag,
    })
}

async fn probe_url(client: &Client, url: &str, headers: &RequestHeaders) -> Result<ProbeInfo> {
    let mut info = ProbeInfo {
        hints: Default::default(),
        total_size: None,
        accept_ranges: false,
        suggested_name: extract_name_from_url(url),
        content_type: None,
        etag: None,
    };

    let head_req = headers.apply(client.head(url).header(reqwest::header::ACCEPT_ENCODING, "identity").timeout(Duration::from_secs(10)));
    if let Ok(resp) = head_req.send().await {
        if resp.status().is_success() {
            info.hints = crate::mirrors::parse(resp.url(), resp.headers());
            if let Some(et) = resp
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .and_then(clean_strong_etag)
            {
                info.etag = Some(et);
            }
            if let Some(len) = resp
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
            {
                info.total_size = Some(len);
            }
            if let Some(ct) = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
            {
                info.content_type = Some(ct.to_string());
            }
            if let Some(ar) = resp
                .headers()
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
            {
                if ar.to_ascii_lowercase().contains("bytes") {
                    info.accept_ranges = true;
                }
            }
            if let Some(cd) = resp
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
            {
                if let Some(name) = parse_content_disposition_filename(cd) {
                    info.suggested_name = Some(name);
                }
            }
        }
    }

    if info.total_size.is_none() || !info.accept_ranges {
        let range_req = headers.apply(
            client
                .get(url)
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .header(RANGE, "bytes=0-0")
                .timeout(Duration::from_secs(10)),
        );
        if let Ok(resp) = range_req.send().await {
            if let Some(ct) = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
            {
                if info.content_type.is_none() {
                    info.content_type = Some(ct.to_string());
                }
            }
            if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                if let Some((0, 0, total)) = response_range(&resp) {
                    if info.hints.urls.is_empty() {
                        let hints = crate::mirrors::parse(resp.url(), resp.headers());
                        if !hints.urls.is_empty() { info.hints = hints; }
                    }
                    info.accept_ranges = true;
                    info.total_size = Some(total);
                    if let Some(tag) = resp.headers().get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok()).and_then(clean_strong_etag)
                    {
                        info.etag = Some(tag);
                    }
                }
            } else if resp.status().is_success() && info.total_size.is_none() {
                if let Some(len) = resp
                    .headers()
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    info.total_size = Some(len);
                }
            }
        }
    }

    Ok(info)
}

fn parse_content_disposition_filename(header: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for part in header.split(';') {
        let p = part.trim();
        let lower = p.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let val = &p["filename*=".len()..];
            if let Some(encoded) = val.split("''").nth(1) {
                return Some(sanitize_filename(&percent_decode(encoded.trim_matches('"'))));
            }
        }
        if lower.starts_with("filename=") && fallback.is_none() {
            let val = &p["filename=".len()..];
            fallback = Some(sanitize_filename(&percent_decode(val.trim_matches('"'))));
        }
    }
    fallback
}

fn extract_name_from_url(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let last = without_query.rsplit('/').next()?;
    let decoded = percent_decode(last);
    if decoded.is_empty() || !decoded.contains('.') {
        return None;
    }
    Some(sanitize_filename(&decoded))
}

#[cfg(target_os = "windows")]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write byte chunk to disk",
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = file.write_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write byte chunk to disk",
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn save_range_state(state_path: &Path, url: &str, etag: &Option<String>, total_size: u64, expected_sha256: &Option<String>, slices: &[Arc<ActiveSlice>]) -> Result<()> {
    let persisted = RangeState {
        expected_sha256: expected_sha256.clone(),
        etag: etag.clone(),
        url: url.to_string(),
        total_size,
        slices: slices
            .iter()
            .map(|s| PersistedSlice {
                id: s.id,
                start: s.start,
                end: s.end.load(Ordering::Acquire),
                cursor: s.cursor.load(Ordering::Acquire),
            })
            .collect(),
    };
    crate::manifest::write_atomic(state_path, &serde_json::to_vec(&persisted)?)
        .context("Could not save download checkpoint")
}

/// Syncs slice snapshots AND computes mathematically exact `done_bytes` from slice sums
/// (preventing any overlap double-counting during dynamic work-stealing).
fn sync_progress_slices(progress: &ProgressHandle, slices: &[Arc<ActiveSlice>]) -> u64 {
    let mut done_count = 0usize;
    let mut exact_bytes = 0u64;
    let snaps: Vec<SegmentSnapshot> = slices
        .iter()
        .map(|s| {
            let snap = s.snapshot();
            exact_bytes = exact_bytes.saturating_add(snap.done);
            if snap.status == "done" {
                done_count += 1;
            }
            snap
        })
        .collect();
    progress.chunks_total.store(snaps.len(), Ordering::Relaxed);
    progress.chunks_done.store(done_count, Ordering::Relaxed);
    progress.done_bytes.store(exact_bytes, Ordering::Relaxed);
    if let Ok(mut w) = progress.segments.write() {
        *w = snaps;
    }
    exact_bytes
}

fn parse_byte_range(value: &str) -> Option<(u64, u64, u64)> {
    let (unit, range) = value.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (bounds, size) = range.split_once('/')?;
    let (first, last) = bounds.split_once('-')?;
    let (first, last, size) = (first.parse().ok()?, last.parse().ok()?, size.parse().ok()?);
    (first <= last && last < size).then_some((first, last, size))
}

fn response_range(resp: &reqwest::Response) -> Option<(u64, u64, u64)> {
    parse_byte_range(resp.headers().get("content-range")?.to_str().ok()?)
}

fn finish_download(
    part: &Path,
    destination: &Path,
    size: u64,
    expected: Option<&str>,
) -> Result<(Option<String>, String)> {
    anyhow::ensure!(part.metadata()?.len() == size, "Incomplete download");
    let result = if expected.is_some() || size <= AUTO_HASH_MAX_BYTES {
        let (actual, _) = sha256_file(part)?;
        let status = if let Some(hash) = expected {
            anyhow::ensure!(actual.eq_ignore_ascii_case(hash.trim()), "SHA-256 mismatch. Original destination preserved.");
            "verified"
        } else {
            "computed"
        };
        (Some(actual), status.to_string())
    } else {
        (None, "skipped".to_string())
    };
    std::fs::rename(part, destination).context("Could not move completed download into place")?;
    Ok(result)
}

// Per-download estimates, never shared across URLs or persisted.
#[derive(Default)]
struct SourceLoad {
    active: usize,
    rate: u64,
}

type Pool = Arc<std::sync::Mutex<Vec<SourceLoad>>>;
struct Reservation(Pool, usize);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.lock().unwrap()[self.1].active -= 1;
    }
}
impl Reservation {
    fn acquire(pool: &Pool, errors: &[AtomicUsize], avoid: Option<usize>) -> Self {
        let mut loads = pool.lock().unwrap();
        let i = (0..loads.len())
            .filter(|&i| loads.len() == 1 || Some(i) != avoid)
            .max_by_key(|&i| {
                let load = &loads[i];
                let score = if load.rate == 0 && load.active == 0 {
                    u64::MAX
                } else {
                    load.rate.max(1_024) / (1 + load.active as u64)
                };
                (std::cmp::Reverse(errors[i].load(Ordering::Relaxed)), score,
                 std::cmp::Reverse(load.active), std::cmp::Reverse(i))
            }).unwrap();
        loads[i].active += 1;
        Self(pool.clone(), i)
    }
    // Start small, then aim for roughly one second of useful work per range.
    fn range_size(&self) -> u64 {
        let rate = self.0.lock().unwrap()[self.1].rate;
        rate.clamp(512 * 1024, 16 * 1024 * 1024)
    }
    fn record(&self, bytes: u64, elapsed: Duration) {
        if bytes < 65536 { return; }
        let sample = (bytes as f64 / elapsed.as_secs_f64().max(0.001)) as u64;
        let mut loads = self.0.lock().unwrap();
        let rate = &mut loads[self.1].rate;
        *rate = if *rate == 0 { sample } else { (*rate * 3 + sample) / 4 };
    }
}

/// Turbo multi-segment download engine with:
/// - Adaptive auto-concurrency (4 -> 8 -> 16 -> 24 -> 32 while throughput improves)
/// - Multi-mirror racing (primary URL + mirrors)
/// - Session-aware headers (`Referer`, `User-Agent`, `Cookie`)
/// - Lock-free direct positional disk writes + exact-byte resume
/// - Bandwidth token-bucket limiter + interruptible backoff
/// - SHA-256 verification
pub async fn download_direct(
    client: &Client,
    url: &str,
    out_dir: &Path,
    opts: &DownloadOptions,
    progress: Option<ProgressHandle>,
) -> Result<DownloadReport> {
    std::fs::create_dir_all(out_dir)?;
    let started = Instant::now();
    if let Some(hash) = opts.expected_sha256.as_deref() {
        let hash = hash.trim();
        anyhow::ensure!(is_valid_sha256(hash),
            "Expected SHA-256 must contain 64 hexadecimal digits");
    }
    let interrupted = ProgressHandle::interrupted(progress.as_ref());
    tokio::pin!(interrupted);
    let probe = tokio::select! {
        biased;
        reason = &mut interrupted => anyhow::bail!("{}", reason),
        result = probe_url(client, url, &opts.headers) => result?,
    };

    let eligible = opts.concurrency > 1 && probe.accept_ranges
        && probe.total_size.is_some_and(|n| n >= MIN_PARALLEL_FILE_BYTES);
    let automatic = eligible && opts.auto_mirrors && !probe.hints.urls.is_empty()
        && (url.starts_with("https://") || url.starts_with("http://127."));
    let expected_sha256 = opts.expected_sha256.as_deref().map(|v| v.trim().to_ascii_lowercase())
        .or_else(|| probe.hints.digest.clone());
    // Never assemble bytes from separate requests without an identity check.
    let can_resume = probe.accept_ranges && (expected_sha256.is_some() || probe.etag.is_some());
    let mut sources = vec![url.to_string()];
    // Mixed-source bytes require an independent final integrity check.
    for m in opts.mirrors.iter().filter(|_| eligible && expected_sha256.is_some()).take(32) {
        let trimmed = m.trim();
        if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            && !sources.iter().any(|s| s == trimmed)
        {
            sources.push(trimmed.to_string());
        }
    }
    let manual_count = sources.len();
    let mut mirror_client = client.clone();
    if automatic && expected_sha256.is_some() && (probe.hints.digest.is_none() || probe.hints.digest == expected_sha256) {
        if let Ok(safe_client) = crate::mirrors::client() {
            mirror_client = safe_client;
            for candidate in &probe.hints.urls {
                if !sources.contains(candidate) && sources.len() < 33 {
                    sources.push(candidate.clone());
                }
            }
        }
    }
    let discovered = sources.len() - manual_count;
    let used_sources = Arc::new(AtomicU64::new(0));
    let pool: Pool = Arc::new(std::sync::Mutex::new(
        (0..sources.len()).map(|_| SourceLoad::default()).collect()
    ));
    let sources = Arc::new(sources);
    let mirror_errors: Arc<Vec<AtomicUsize>> = Arc::new(
        (0..sources.len()).map(|_| AtomicUsize::new(0)).collect(),
    );

    let raw_file_name = opts
        .output_name
        .as_deref()
        .map(sanitize_filename)
        .or(probe.suggested_name)
        .unwrap_or_else(|| "download.bin".to_string());

    let previous = std::fs::read(out_dir.join(format!("{raw_file_name}.cbstate.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RangeState>(&bytes).ok());
    let resuming_same = can_resume && out_dir.join(format!("{raw_file_name}.part")).is_file()
        && previous.as_ref().is_some_and(|st| {
            st.url == url && st.expected_sha256 == expected_sha256 && st.etag == probe.etag && st.total_size == probe.total_size.unwrap_or(0)
        });
    let file_name = if opts.auto_rename_on_conflict && (!resuming_same || out_dir.join(&raw_file_name).exists()) {
        crate::sysinfo::resolve_unique_filename(out_dir, &raw_file_name)
    } else {
        raw_file_name.clone()
    };

    if let Some(sz) = probe.total_size {
        if !resuming_same {
            crate::sysinfo::ensure_disk_space(out_dir, sz)?;
        }
    }

    let final_path = out_dir.join(&file_name);
    let part_path = out_dir.join(format!("{}.part", file_name));
    let state_path = out_dir.join(format!("{}.cbstate.json", file_name));

    let max_concurrency = opts.concurrency.clamp(1, 32);
    let mut initial_target = if let Some(hint) = opts.initial_threads_hint {
        hint.clamp(1, max_concurrency)
    } else if opts.auto_tune && max_concurrency > 4 {
        4
    } else {
        max_concurrency
    };

    if sources.len() > 1 {
        initial_target = initial_target.max(sources.len().min(8).min(max_concurrency));
    }
    if let Some(ref p) = progress {
        if let Ok(mut n) = p.file_name.write() {
            *n = file_name.clone();
        }
        if let Ok(mut sp) = p.save_path.write() {
            *sp = final_path.display().to_string();
        }
        p.multi_source.store(sources.len() > 1, Ordering::Relaxed);
        p.resumable.store(can_resume, Ordering::Relaxed);
        p.active_threads_target
            .store(initial_target, Ordering::Relaxed);
        if opts.auto_tune {
            p.set_tuning_note(&format!(
                "Auto-tune: starting at {} thr (max {})",
                initial_target, max_concurrency
            ));
        } else {
            p.set_tuning_note(&format!("Manual: {} threads", max_concurrency));
        }
    }

    let use_parallel = can_resume
        && probe
            .total_size
            .map(|s| s >= MIN_PARALLEL_FILE_BYTES)
            .unwrap_or(false)
        && max_concurrency > 1;

    if use_parallel {
        let total_size = probe.total_size.unwrap();

        let loaded_state = previous.filter(|st| {
            resuming_same && file_name == raw_file_name && st.covers_file(total_size)
                && part_path.metadata().is_ok_and(|m| m.len() == total_size)
        });

        let slices_vec: Vec<Arc<ActiveSlice>> = if let Some(st) = loaded_state {
            st.slices
                .into_iter()
                .map(|ps| ActiveSlice::new(ps.id, ps.start, ps.end, ps.cursor))
                .collect()
        } else {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&part_path)?;
            f.set_len(total_size)?;

            let count = max_concurrency
                .min((total_size / (512 * 1024)).max(1) as usize)
                .max(1);
            let base = total_size / count as u64;
            let mut v = Vec::with_capacity(count);
            let mut offset = 0u64;
            for i in 0..count {
                let end = if i + 1 == count {
                    total_size - 1
                } else {
                    offset + base - 1
                };
                v.push(ActiveSlice::new(i, offset, end, offset));
                offset = end + 1;
            }
            v
        };

        // Persist the new layout before any worker can write. In particular,
        // a crash must not leave a previous single-stream checkpoint in use.
        save_range_state(&state_path, url, &probe.etag, total_size, &expected_sha256, &slices_vec)?;
        let initial_done_slices = slices_vec.iter().filter(|s| s.is_done()).count();
        let initial_bytes: u64 = slices_vec.iter().map(|s| s.completed_bytes()).sum();
        if let Some(ref p) = progress {
            p.total_bytes.store(total_size, Ordering::Relaxed);
            sync_progress_slices(p, &slices_vec);
        }

        let file = Arc::new(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&part_path)?,
        );
        let shared_slices = Arc::new(Mutex::new(slices_vec));
        let (stop_bg, mut bg_stop) = tokio::sync::oneshot::channel::<()>();
        let active_target = Arc::new(AtomicUsize::new(initial_target));
        let final_tuning_note = Arc::new(RwLock::new(if opts.auto_tune {
            format!("Auto {} thr", initial_target)
        } else {
            format!("Manual {} thr", max_concurrency)
        }));
        let max_retries = opts.max_retries;
        let backoff_secs = opts.retry_backoff_secs.max(1);
        let auto_tune = opts.auto_tune;
        let limiter = opts.limiter.clone();
        let job_limiter = opts.job_limiter.clone();
        let req_headers = Arc::new(opts.headers.clone());

        // Background telemetry sync, periodic state flusher, adaptive tuner, AND speculative tail hedging!
        let bg_slices = shared_slices.clone();
        let bg_state_path = state_path.clone();
        let bg_url = url.to_string();
        let bg_etag = probe.etag.clone();
        let bg_hash = expected_sha256.clone();
        let bg_prog = progress.clone();
        let bg_target = active_target.clone();
        let bg_note = final_tuning_note.clone();
        let bg_client = client.clone();
        let bg_sources = sources.clone();
        let bg_mirror_client = mirror_client.clone();
        let bg_used = used_sources.clone();
        let bg_mirror_errors = mirror_errors.clone();
        let bg_headers = req_headers.clone();
        let bg_file = file.clone();
        let tail_hedging = opts.tail_hedging;
        let bg_started = started;
        let source_label = if sources.len() > 1 {
            format!(" · {} sources · {} discovered", sources.len(), discovered)
        } else { String::new() };
        if let Some(ref p) = progress {
            if !source_label.is_empty() { p.set_tuning_note(&format!("Parallel{}", source_label)); }
        }
        let bg_handle = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(280));
            let mut last_flush = Instant::now();
            let mut last_tune = Instant::now();
            let mut last_tune_bytes = initial_bytes;
            let mut best_mbps = 0.0f64;
            let mut locked = false;
            let mut hedge_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
            let steps = [4usize, 8, 16, 24, 32];

            loop {
                tokio::select! {
                    biased;
                    _ = &mut bg_stop => break,
                    _ = tick.tick() => {}
                }
                let guard = bg_slices.lock().await;
                let cur_bytes = if let Some(ref p) = bg_prog {
                    sync_progress_slices(p, &guard)
                } else {
                    guard.iter().map(|s| s.completed_bytes()).sum()
                };

                if last_flush.elapsed() >= Duration::from_millis(1200) {
                    let _ = save_range_state(&bg_state_path, &bg_url, &bg_etag, total_size, &bg_hash, &guard);
                    last_flush = Instant::now();
                }

                // Speculative tail hedging: when <= 2 active slices remain and one stalls (< 25% avg),
                // race a duplicate request on the healthiest mirror (or fresh socket) for the tail.
                if tail_hedging && bg_started.elapsed() >= Duration::from_secs(2) {
                    let pending_cnt = guard.iter().filter(|s| !s.is_done() && s.get_status() == "pending").count();
                    let active_vec: Vec<Arc<ActiveSlice>> = guard
                        .iter()
                        .filter(|s| !s.is_done() && s.get_status() == "active")
                        .cloned()
                        .collect();
                    if pending_cnt == 0 && !active_vec.is_empty() && active_vec.len() <= 2 {
                        let elapsed = bg_started.elapsed().as_secs_f64().max(0.5);
                        let avg_bps = cur_bytes.saturating_sub(initial_bytes) as f64 / elapsed;
                        for slow in active_vec {
                            let rem = slow.remaining();
                            let s_bps = slow.speed_bps.load(Ordering::Relaxed) as f64;
                            if (256 * 1024..=4 * 1024 * 1024).contains(&rem)
                                && avg_bps > 16_384.0
                                && s_bps < avg_bps * 0.25
                                && slow
                                    .hedged
                                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                                    .is_ok()
                            {
                                let hedge_start = slow.cursor.load(Ordering::Acquire);
                                let hedge_end = slow.end.load(Ordering::Acquire);
                                if hedge_start <= hedge_end && (hedge_end - hedge_start + 1) <= 4 * 1024 * 1024 {
                                    let best_m = if bg_sources.len() > 1 {
                                        let idx = (slow.id + 1) % bg_sources.len();
                                        let min_i = (0..bg_sources.len())
                                            .min_by_key(|&i| bg_mirror_errors[i].load(Ordering::Relaxed))
                                            .unwrap_or(0);
                                        if bg_mirror_errors[idx].load(Ordering::Relaxed) <= bg_mirror_errors[min_i].load(Ordering::Relaxed) + 1 {
                                            idx
                                        } else {
                                            min_i
                                        }
                                    } else {
                                        0
                                    };
                                    let h_url = bg_sources[best_m].clone();
                                    let h_tag = if best_m == 0 { bg_etag.clone() } else { None };
                                    let h_client = if best_m >= manual_count { bg_mirror_client.clone() } else { bg_client.clone() };
                                    let h_used = bg_used.clone();
                                    let source_label = source_label.clone();
                                    let h_hdrs = if best_m == 0 { bg_headers.clone() } else { Arc::new(RequestHeaders::default()) };
                                    let h_file = bg_file.clone();
                                    let h_note = bg_note.clone();
                                    let h_prog = bg_prog.clone();
                                    let h_slice = slow.clone();
                                    hedge_tasks.push(tokio::spawn(async move {
                                        let req = h_hdrs.apply(
                                            h_client
                                                .get(&h_url)
                                                .header(RANGE, format!("bytes={}-{}", hedge_start, hedge_end))
                                                .timeout(Duration::from_secs(15)),
                                        );
                                        let Ok(resp) = download_request(req, h_tag.as_deref()).send().await else { return };
                                        if check_version(&resp, h_tag.as_deref()).is_err() { return; }
                                        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT
                                            || response_range(&resp) != Some((hedge_start, hedge_end, total_size))
                                        {
                                            return;
                                        }
                                        let Ok(bytes) = resp.bytes().await else { return };
                                        let expected_len = (hedge_end - hedge_start + 1) as usize;
                                        if bytes.len() != expected_len {
                                            return;
                                        }
                                        let _wl = h_slice.write_lock.lock().await;
                                        let cur = h_slice.cursor.load(Ordering::Acquire);
                                        let cur_end = h_slice.end.load(Ordering::Acquire);
                                        if cur > cur_end || cur > hedge_end || cur < hedge_start {
                                            return;
                                        }
                                        let off = (cur - hedge_start) as usize;
                                        let end_off = (cur_end.min(hedge_end) - hedge_start + 1) as usize;
                                        if end_off <= off || end_off > bytes.len() {
                                            return;
                                        }
                                        if write_all_at(&h_file, &bytes[off..end_off], cur).is_ok() {
                                            h_used.fetch_or(1u64 << best_m, Ordering::Relaxed);
                                            h_slice.cursor.store(cur + (end_off - off) as u64, Ordering::Release);
                                            if h_slice.is_done() {
                                                h_slice.speed_bps.store(0, Ordering::Relaxed);
                                                h_slice.set_status("done");
                                                let note = format!("Tail hedged #{} won race", h_slice.id + 1);
                                                if let Ok(mut w) = h_note.write() {
                                                    *w = note.clone();
                                                }
                                                if let Some(ref p) = h_prog {
                                                    p.set_tuning_note(&format!("{note}{source_label}"));
                                                }
                                            }
                                        }
                                    }));
                                }
                            }
                        }
                    }
                }

                // Start testing the next worker count early when enough bytes remain.
                let warm = best_mbps == 0.0 && cur_bytes.saturating_sub(initial_bytes) >= 512 * 1024
                    && total_size.saturating_sub(cur_bytes) >= 4 * 1024 * 1024;
                let window = Duration::from_millis(if warm { 700 } else { 1800 });
                if auto_tune && !locked && last_tune.elapsed() >= window {
                    let dt = last_tune.elapsed().as_secs_f64().max(0.1);
                    let delta = cur_bytes.saturating_sub(last_tune_bytes);
                    let cur_mbps = (delta as f64 * 8.0) / (dt * 1_000_000.0);
                    let retries_total: usize = guard
                        .iter()
                        .map(|s| s.retries.load(Ordering::Relaxed))
                        .sum();
                    let cur_t = bg_target.load(Ordering::Relaxed);

                    let note = if retries_total >= 4 && cur_t > 4 {
                        locked = true;
                        let reduced = (cur_t / 2).max(4);
                        bg_target.store(reduced, Ordering::Relaxed);
                        format!("Auto {} thr · Backed off (retries)", reduced)
                    } else if best_mbps == 0.0 || cur_mbps >= best_mbps * 1.10 {
                        best_mbps = cur_mbps.max(best_mbps);
                        if let Some(&next) = steps.iter().find(|&&s| s > cur_t && s <= max_concurrency) {
                            bg_target.store(next, Ordering::Relaxed);
                            format!("Auto-tuning → {} thr ({:.1} Mbps)", next, cur_mbps)
                        } else if cur_t < max_concurrency {
                            bg_target.store(max_concurrency, Ordering::Relaxed);
                            format!("Auto-tuning → {} thr ({:.1} Mbps)", max_concurrency, cur_mbps)
                        } else {
                            locked = true;
                            format!("Auto {} thr · Optimal ({:.1} Mbps)", cur_t, cur_mbps)
                        }
                    } else {
                        locked = true;
                        format!("Auto {} thr · Server/link ceiling ({:.1} Mbps)", cur_t, cur_mbps.max(best_mbps))
                    };

                    if let Ok(mut w) = bg_note.write() {
                        *w = note.clone();
                    }
                    if let Some(ref p) = bg_prog {
                        p.active_threads_target.store(bg_target.load(Ordering::Relaxed), Ordering::Relaxed);
                        p.set_tuning_note(&format!("{note}{source_label}"));
                    }

                    last_tune = Instant::now();
                    last_tune_bytes = cur_bytes;
                }
            }
            for h in hedge_tasks {
                h.abort();
                let _ = h.await;
            }
        });

        let mut join_set = JoinSet::new();
        for worker_idx in 0..max_concurrency {
            let client = client.clone();
            let sources = sources.clone();
            let mirror_errors = mirror_errors.clone();
            let pool = pool.clone();
            let worker_mirror_client = mirror_client.clone();
            let worker_used = used_sources.clone();
            let file = file.clone();
            let shared_slices = shared_slices.clone();
            let progress = progress.clone();
            let active_target = active_target.clone();
            let limiter = limiter.clone();
            let job_limiter = job_limiter.clone();
            let req_headers = req_headers.clone();
            let primary_etag = probe.etag.clone();

            join_set.spawn(async move {
                loop {
                    if let Some(ref p) = progress {
                        if p.is_cancelled() {
                            anyhow::bail!("{}", CANCELLED_SENTINEL);
                        }
                        if p.is_paused() {
                            anyhow::bail!("{}", PAUSED_SENTINEL);
                        }
                    }

                    // Gate extra workers until adaptive auto-concurrency ramps them up.
                    if worker_idx >= active_target.load(Ordering::Relaxed) {
                        let work_left = shared_slices.lock().await.iter().any(|s| !s.is_done());
                        if !work_left {
                            break;
                        }
                        if !interruptible_sleep(Duration::from_millis(250), progress.as_ref()).await {
                            if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                anyhow::bail!("{}", CANCELLED_SENTINEL);
                            }
                            anyhow::bail!("{}", PAUSED_SENTINEL);
                        }
                        continue;
                    }

                    // Claim pending slice OR dynamically steal half of largest active slice.
                    let next_slice = {
                        let mut guard = shared_slices.lock().await;
                        if let Some(s) = guard
                            .iter()
                            .find(|s| !s.is_done() && s.get_status() == "pending")
                            .cloned()
                        {
                            s.set_status("active");
                            Some(s)
                        } else {
                            let mut best: Option<(Arc<ActiveSlice>, u64)> = None;
                            for s in guard.iter() {
                                if s.get_status() == "active" {
                                    let rem = s.remaining();
                                    if rem >= MIN_SPLIT_BYTES
                                        && best.as_ref().map(|(_, b)| rem > *b).unwrap_or(true)
                                    {
                                        best = Some((s.clone(), rem));
                                    }
                                }
                            }
                            if let Some((victim, _)) = best {
                                // Keep the split boundary consistent with writes and hedges.
                                let _write = victim.write_lock.lock().await;
                                let rem = victim.remaining();
                                if guard.len() < 32 && rem >= MIN_SPLIT_BYTES {
                                    let v_cur = victim.cursor.load(Ordering::Acquire);
                                    let v_end = victim.end.load(Ordering::Acquire);
                                    let mid = v_cur + (rem / 2);
                                    if mid < v_end && mid >= v_cur {
                                        victim.end.store(mid, Ordering::Release);
                                        let new_id = guard.len();
                                        let stolen = ActiveSlice::new(new_id, mid + 1, v_end, mid + 1);
                                        stolen.set_status("active");
                                        guard.push(stolen.clone());
                                        Some(stolen)
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                    };

                    let Some(slice) = next_slice else {
                        break;
                    };

                    let mut attempt = 0u32;
                    let mut previous_source = None;
                    loop {
                        if let Some(ref p) = progress {
                            if p.is_cancelled() {
                                slice.set_status("error");
                                anyhow::bail!("{}", CANCELLED_SENTINEL);
                            }
                            if p.is_paused() {
                                slice.speed_bps.store(0, Ordering::Relaxed);
                                slice.set_status("paused");
                                anyhow::bail!("{}", PAUSED_SENTINEL);
                            }
                        }

                        let start_cur = slice.cursor.load(Ordering::Acquire);
                        let end_now = slice.end.load(Ordering::Acquire);
                        if start_cur > end_now {
                            slice.speed_bps.store(0, Ordering::Relaxed);
                            slice.set_status("done");
                            break;
                        }

                        let slot = Reservation::acquire(&pool, &mirror_errors, previous_source);
                        let mirror_idx = slot.1;
                        previous_source = Some(mirror_idx);
                        // Rebalance long transfers without restarting completed bytes.
                        let end_now = if sources.len() > 1 {
                            end_now.min(start_cur.saturating_add(slot.range_size() - 1))
                        } else { end_now };
                        let started = Instant::now();
                        slice.set_status("active");
                        let source_client = if mirror_idx >= manual_count { &worker_mirror_client } else { &client };
                        let req = source_client.get(&sources[mirror_idx])
                            .header(RANGE, format!("bytes={}-{}", start_cur, end_now));
                        let req = if mirror_idx == 0 { req_headers.apply(req) } else { req };
                        let expected = if mirror_idx == 0 { primary_etag.as_deref() } else { None };
                        let response = download_request(req, expected).send().await;
                        if let Ok(resp) = &response {
                            check_version(resp, expected)?;
                        }
                        match response {
                            Ok(resp)
                                if (resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
                                    && response_range(&resp) == Some((start_cur, end_now, total_size)))
                                    || (resp.status() == reqwest::StatusCode::OK
                                        && start_cur == 0
                                        && end_now.saturating_add(1) >= total_size) =>
                            {
                                let mut stream = resp.bytes_stream();
                                let mut reported = false;
                                let mut win_start = Instant::now();
                                let mut win_bytes = 0u64;
                                let mut stream_err: Option<anyhow::Error> = None;

                                while let Some(item) = stream.next().await {
                                    if let Some(ref p) = progress {
                                        if p.is_cancelled() {
                                            slice.set_status("error");
                                            anyhow::bail!("{}", CANCELLED_SENTINEL);
                                        }
                                        if p.is_paused() {
                                            slice.speed_bps.store(0, Ordering::Relaxed);
                                            slice.set_status("paused");
                                            anyhow::bail!("{}", PAUSED_SENTINEL);
                                        }
                                    }

                                    match item {
                                        Ok(chunk) => {
                                            let written_n = {
                                                let _wl = slice.write_lock.lock().await;
                                                let cur = slice.cursor.load(Ordering::Acquire);
                                                let cur_end = slice.end.load(Ordering::Acquire);
                                                if cur > cur_end {
                                                    None
                                                } else {
                                                    if cur > end_now { break; }
                                                    let allowed = (cur_end.min(end_now) - cur + 1) as usize;
                                                    let to_write = &chunk[..chunk.len().min(allowed)];
                                                    if let Err(io_err) = write_all_at(&file, to_write, cur) {
                                                        stream_err = Some(io_err.into());
                                                        break;
                                                    }
                                                    let n = to_write.len() as u64;
                                                    slice.cursor.store(cur + n, Ordering::Release);
                                                    Some((n, cur + n > cur_end))
                                                }
                                            };
                                            let Some((n, finished_slice)) = written_n else {
                                                break;
                                            };

                                            if let Some(ref lim) = limiter {
                                                if !lim.throttle(n, progress.as_ref()).await {
                                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                                    }
                                                    slice.set_status("paused");
                                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                                }
                                            }
                                            if let Some(ref lim) = job_limiter {
                                                if !lim.throttle(n, progress.as_ref()).await {
                                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                                    }
                                                    slice.set_status("paused");
                                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                                }
                                            }

                                            if !reported && n > 0 {
                                                worker_used.fetch_or(1u64 << mirror_idx, Ordering::Relaxed);
                                                reported = true;
                                            }
                                            win_bytes += n;
                                            let dt = win_start.elapsed().as_secs_f64();
                                            if dt >= 0.25 {
                                                let bps = (win_bytes as f64 / dt) as u64;
                                                slice.speed_bps.store(bps, Ordering::Relaxed);
                                                win_bytes = 0;
                                                win_start = Instant::now();
                                            }

                                            if finished_slice || slice.cursor.load(Ordering::Acquire) > end_now {
                                                break;
                                            }
                                        }
                                        Err(e) => {
                                            stream_err = Some(e.into());
                                            break;
                                        }
                                    }
                                }

                                let cursor = slice.cursor.load(Ordering::Acquire);
                                if cursor > end_now || slice.is_done() {
                                    slot.record(cursor.saturating_sub(start_cur), started.elapsed());
                                    if !slice.is_done() {
                                        previous_source = None;
                                        attempt = 0;
                                        continue;
                                    }
                                }
                                if slice.is_done() {
                                    slice.speed_bps.store(0, Ordering::Relaxed);
                                    slice.set_status("done");
                                    break;
                                }

                                let err = stream_err.unwrap_or_else(|| {
                                    anyhow::anyhow!("unexpected EOF before slice completed")
                                });
                                {
                                    drop(slot);
                                    mirror_errors[mirror_idx].fetch_add(1, Ordering::Relaxed);
                                    attempt += 1;
                                    // Switch once without sleeping while a healthy alternative is available.
                                    if attempt == 1 && sources.len() > 1 && (max_retries > 0 || mirror_idx >= manual_count) { continue; }
                                    slice.retries.store(attempt as usize, Ordering::Relaxed);
                                    slice.speed_bps.store(0, Ordering::Relaxed);
                                    slice.set_status("retry");
                                    if attempt > max_retries {
                                        slice.set_status("error");
                                        return Err(err).with_context(|| {
                                            format!(
                                                "thread #{} failed after {} retries",
                                                slice.id + 1,
                                                max_retries
                                            )
                                        });
                                    }
                                    let wait = Duration::from_secs(
                                        (backoff_secs * attempt.min(5) as u64).min(12),
                                    );
                                    if !interruptible_sleep(wait, progress.as_ref()).await {
                                        if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                            anyhow::bail!("{}", CANCELLED_SENTINEL);
                                        }
                                        slice.set_status("paused");
                                        anyhow::bail!("{}", PAUSED_SENTINEL);
                                    }
                                }
                            }
                            Ok(resp) => {
                                drop(slot);
                                mirror_errors[mirror_idx].fetch_add(1, Ordering::Relaxed);
                                attempt += 1;
                                // Switch once without sleeping while a healthy alternative is available.
                                if attempt == 1 && sources.len() > 1 && (max_retries > 0 || mirror_idx >= manual_count) { continue; }
                                slice.retries.store(attempt as usize, Ordering::Relaxed);
                                slice.speed_bps.store(0, Ordering::Relaxed);
                                slice.set_status("retry");
                                if attempt > max_retries {
                                    slice.set_status("error");
                                    anyhow::bail!(
                                        "thread #{} received an invalid range response (HTTP {})",
                                        slice.id + 1,
                                        resp.status()
                                    );
                                }
                                if !interruptible_sleep(
                                    Duration::from_secs(backoff_secs),
                                    progress.as_ref(),
                                )
                                .await
                                {
                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                    }
                                    slice.set_status("paused");
                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                }
                            }
                            Err(e) => {
                                drop(slot);
                                mirror_errors[mirror_idx].fetch_add(1, Ordering::Relaxed);
                                attempt += 1;
                                // Switch once without sleeping while a healthy alternative is available.
                                if attempt == 1 && sources.len() > 1 && (max_retries > 0 || mirror_idx >= manual_count) { continue; }
                                slice.retries.store(attempt as usize, Ordering::Relaxed);
                                slice.speed_bps.store(0, Ordering::Relaxed);
                                slice.set_status("retry");
                                if attempt > max_retries {
                                    slice.set_status("error");
                                    return Err(e).with_context(|| {
                                        format!(
                                            "thread #{} failed after {} retries",
                                            slice.id + 1,
                                            max_retries
                                        )
                                    });
                                }
                                let wait = Duration::from_secs(
                                    (backoff_secs * attempt.min(5) as u64).min(12),
                                );
                                if !interruptible_sleep(wait, progress.as_ref()).await {
                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                    }
                                    slice.set_status("paused");
                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                }
                            }
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            });
        }

        let mut paused_hit = false;
        let mut cancelled_hit = false;
        let mut first_err: Option<anyhow::Error> = None;

        loop {
            let res = tokio::select! {
                biased;
                reason = &mut interrupted => {
                    cancelled_hit = reason == CANCELLED_SENTINEL;
                    paused_hit = !cancelled_hit;
                    break;
                }
                res = join_set.join_next() => res,
            };
            match res {
                None => break,
                Some(Ok(Ok(()))) => {
                    // Do not wait for idle workers to wake up after the final byte.
                    if shared_slices.lock().await.iter().all(|s| s.get_status() == "done") {
                        break;
                    }
                    continue;
                }
                Some(Ok(Err(e))) => {
                    let s = e.to_string();
                    if s.contains(CANCELLED_SENTINEL) {
                        cancelled_hit = true;
                    } else if s.contains(PAUSED_SENTINEL) {
                        paused_hit = true;
                    } else if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Some(Err(e)) => {
                    first_err = Some(anyhow::anyhow!("download worker panicked: {}", e));
                }
            }
            // A failed worker can leave pending ranges that gated workers cannot claim.
            break;
        }

        let _ = stop_bg.send(());
        join_set.shutdown().await;
        bg_handle.await.context("download progress task failed")?;

        let final_slices = shared_slices.lock().await;
        let final_done_bytes = if let Some(ref p) = progress {
            sync_progress_slices(p, &final_slices)
        } else {
            final_slices.iter().map(|s| s.completed_bytes()).sum()
        };
        let total_slices = final_slices.len();

        if cancelled_hit {
            let _ = std::fs::remove_file(&state_path);
            let _ = std::fs::remove_file(&part_path);
            anyhow::bail!("{}", CANCELLED_SENTINEL);
        }
        if paused_hit {
            save_range_state(&state_path, url, &probe.etag, total_size, &expected_sha256, &final_slices)?;
            anyhow::bail!("{}", PAUSED_SENTINEL);
        }
        if let Some(err) = first_err {
            save_range_state(&state_path, url, &probe.etag, total_size, &expected_sha256, &final_slices)?;
            return Err(err);
        }

        anyhow::ensure!(final_done_bytes == total_size, "Incomplete parallel download");
        file.sync_data()?;
        drop(final_slices);
        drop(file);

        let _ = std::fs::remove_file(&state_path);
        let (sha256, hash_status) = finish_download(
            &part_path, &final_path, total_size, expected_sha256.as_deref(),
        )?;
        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let fetched_bytes = final_done_bytes.saturating_sub(initial_bytes);
        let mbps = (fetched_bytes as f64 * 8.0) / (elapsed * 1_000_000.0);
        let mut tuning_note = final_tuning_note
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();

        if sources.len() > 1 {
            tuning_note.push_str(&format!(" · {} of {} sources used · {} discovered",
                used_sources.load(Ordering::Relaxed).count_ones(), sources.len(), discovered));
        }
        return Ok(DownloadReport {
            output_path: final_path.display().to_string(),
            file_name,
            total_bytes: total_size,
            downloaded_bytes: fetched_bytes,
            chunks_total: total_slices,
            chunks_from_cache: initial_done_slices,
            chunks_from_lan: 0,
            chunks_from_cloud: total_slices.saturating_sub(initial_done_slices),
            elapsed_secs: elapsed,
            effective_mbps: mbps,
            used_parallel_ranges: true,
            sha256,
            hash_status,
            etag: probe.etag.clone(),
            tuning_note,
        });
    }

    // Single-stream resumable fallback.
    let mut existing_len = std::fs::metadata(&part_path)
        .map(|m| m.len())
        .unwrap_or(0);
    // Only a matching single-stream checkpoint describes a contiguous prefix.
    if !resuming_same || file_name != raw_file_name || !can_resume
        || previous.is_none_or(|st| !st.slices.is_empty())
        || probe.total_size.is_some_and(|size| existing_len >= size)
    {
        existing_len = 0;
    }
    if existing_len == 0 && part_path.exists() {
        File::create(&part_path)?;
    }
    let checkpoint = RangeState {
        expected_sha256: expected_sha256.clone(),
        url: url.to_owned(),
        total_size: probe.total_size.unwrap_or(0),
        etag: probe.etag.clone(),
        slices: Vec::new(),
    };
    crate::manifest::write_atomic(&state_path, &serde_json::to_vec(&checkpoint)?)?;
    let cancel_stream = || {
        let _ = std::fs::remove_file(&state_path);
        let _ = std::fs::remove_file(&part_path);
    };
    let mut total_guess = probe.total_size.unwrap_or(0);
    if let Some(ref p) = progress {
        p.total_bytes.store(total_guess, Ordering::Relaxed);
        p.done_bytes.store(existing_len, Ordering::Relaxed);
        p.chunks_total.store(1, Ordering::Relaxed);
        p.chunks_done.store(0, Ordering::Relaxed);
        p.set_tuning_note(if can_resume {
            "Single stream (resumable)"
        } else {
            "Single stream (restarts on interruption)"
        });
        if let Ok(mut segs) = p.segments.write() {
            *segs = vec![SegmentSnapshot {
                id: 0,
                start: 0,
                end: total_guess.saturating_sub(1),
                done: existing_len,
                total: total_guess,
                status: "active".to_string(),
                retries: 0,
                speed_mbps: 0.0,
            }];
        }
    }

    let mut attempt = 0u32;
    let mut downloaded_now = 0u64;
    loop {
        if let Some(ref p) = progress {
            if p.is_cancelled() {
                cancel_stream();
                anyhow::bail!("{}", CANCELLED_SENTINEL);
            }
            if p.is_paused() {
                p.set_segment_status(0, "paused", Some(existing_len), Some(attempt));
                anyhow::bail!("{}", PAUSED_SENTINEL);
            }
        }

        if !can_resume && existing_len != 0 {
            existing_len = 0;
            if let Some(ref p) = progress {
                p.done_bytes.store(0, Ordering::Relaxed);
                p.set_segment_status(0, "retry", Some(0), Some(attempt));
            }
        }
        let target_url = &sources[(attempt as usize) % sources.len()];
        let mut req = opts.headers.apply(client.get(target_url));
        if existing_len > 0 && can_resume {
            req = req.header(RANGE, format!("bytes={}-", existing_len));
        }
        let expected = if target_url == url { probe.etag.as_deref() } else { None };
        let req = download_request(req, expected);
        let response = tokio::select! {
            biased;
            reason = &mut interrupted => {
                if reason == CANCELLED_SENTINEL {
                    cancel_stream();
                }
                anyhow::bail!("{}", reason);
            }
            response = req.send() => response,
        };
        if let Ok(resp) = &response {
            check_version(resp, expected)?;
        }
        match response {
            Ok(resp) if matches!(resp.status(), reqwest::StatusCode::OK | reqwest::StatusCode::PARTIAL_CONTENT) => {
                let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
                let append = partial && can_resume && existing_len > 0;
                if partial {
                    let (start, end, size) = response_range(&resp)
                        .context("Missing or invalid Content-Range")?;
                    anyhow::ensure!(start == existing_len && end.checked_add(1) == Some(size)
                        && (total_guess == 0 || size == total_guess),
                        "Response does not match requested download range");
                    total_guess = size;
                }
                if !append {
                    existing_len = 0;
                }
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(append)
                    .truncate(!append)
                    .open(&part_path)?;
                let mut stream = resp.bytes_stream();
                let mut stream_err: Option<anyhow::Error> = None;
                loop {
                    let item = tokio::select! {
                        biased;
                        reason = &mut interrupted => {
                            drop(file);
                            if reason == CANCELLED_SENTINEL {
                                cancel_stream();
                            } else if let Some(ref p) = progress {
                                p.set_segment_status(0, "paused", Some(existing_len), Some(attempt));
                            }
                            anyhow::bail!("{}", reason);
                        }
                        item = stream.next() => item,
                    };
                    let Some(item) = item else { break };
                    match item {
                        Ok(chunk) => {
                            file.write_all(&chunk)?;
                            let n = chunk.len() as u64;
                            existing_len += n;
                            downloaded_now += n;
                            if let Some(ref lim) = opts.limiter {
                                if !lim.throttle(n, progress.as_ref()).await {
                                    let _ = file.flush();
                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                        drop(file);
                                        cancel_stream();
                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                    }
                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                }
                            }
                            if let Some(ref lim) = opts.job_limiter {
                                if !lim.throttle(n, progress.as_ref()).await {
                                    let _ = file.flush();
                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                        drop(file);
                                        cancel_stream();
                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                    }
                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                }
                            }
                            if let Some(ref p) = progress {
                                p.done_bytes.fetch_add(n, Ordering::Relaxed);
                                if total_guess == 0 {
                                    p.total_bytes.store(existing_len, Ordering::Relaxed);
                                }
                                p.set_segment_status(0, "active", Some(existing_len), Some(attempt));
                            }
                        }
                        Err(e) => {
                            stream_err = Some(e.into());
                            break;
                        }
                    }
                }
                file.flush()?;
                if stream_err.is_none() && total_guess > 0 && existing_len != total_guess {
                    stream_err = Some(anyhow::anyhow!(
                        "unexpected download length ({}/{})",
                        existing_len,
                        total_guess
                    ));
                }
                if let Some(e) = stream_err {
                    attempt += 1;
                    if let Some(ref p) = progress {
                        p.set_segment_status(0, "retry", Some(existing_len), Some(attempt));
                    }
                    if attempt > opts.max_retries {
                        return Err(anyhow::anyhow!(
                            "stream interrupted after {} retries: {}",
                            opts.max_retries,
                            e
                        ));
                    }
                    let wait = Duration::from_secs(
                        (opts.retry_backoff_secs.max(1) * attempt.min(6) as u64).min(15),
                    );
                    if !interruptible_sleep(wait, progress.as_ref()).await {
                        if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                            cancel_stream();
                            anyhow::bail!("{}", CANCELLED_SENTINEL);
                        }
                        anyhow::bail!("{}", PAUSED_SENTINEL);
                    }
                    continue;
                }
                break;
            }
            Ok(resp) => {
                let status = resp.status();
                attempt += 1;
                if attempt > opts.max_retries
                    || (status.is_client_error() && status.as_u16() != 429)
                {
                    anyhow::bail!("server returned HTTP {}", status);
                }
                if !interruptible_sleep(
                    Duration::from_secs(opts.retry_backoff_secs.max(1)),
                    progress.as_ref(),
                )
                .await
                {
                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                        cancel_stream();
                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                    }
                    anyhow::bail!("{}", PAUSED_SENTINEL);
                }
            }
            Err(e) => {
                attempt += 1;
                if attempt > opts.max_retries {
                    return Err(e).context("connection failed after max retries");
                }
                let wait = Duration::from_secs(
                    (opts.retry_backoff_secs.max(1) * attempt.min(6) as u64).min(15),
                );
                if !interruptible_sleep(wait, progress.as_ref()).await {
                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                        cancel_stream();
                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                    }
                    anyhow::bail!("{}", PAUSED_SENTINEL);
                }
            }
        }
    }

    if let Some(ref p) = progress {
        p.chunks_done.store(1, Ordering::Relaxed);
        p.total_bytes.store(existing_len, Ordering::Relaxed);
        p.set_segment_status(0, "done", Some(existing_len), Some(attempt));
    }

    let (sha256, hash_status) = finish_download(
        &part_path, &final_path, existing_len, expected_sha256.as_deref(),
    )?;
    let _ = std::fs::remove_file(&state_path);
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let mbps = (downloaded_now as f64 * 8.0) / (elapsed * 1_000_000.0);

    Ok(DownloadReport {
        output_path: final_path.display().to_string(),
        file_name,
        total_bytes: existing_len,
        downloaded_bytes: downloaded_now,
        chunks_total: 1,
        chunks_from_cache: 0,
        chunks_from_lan: 0,
        chunks_from_cloud: 1,
        elapsed_secs: elapsed,
        effective_mbps: mbps,
        used_parallel_ranges: false,
        sha256,
        hash_status,
        etag: probe.etag,
        tuning_note: "Single stream".to_string(),
    })
}

/// Pulls a CloudBridge `manifest.json` from a URL or local path.
pub async fn pull_manifest(
    client: &Client,
    manifest_source: &str,
    out_dir: &Path,
    cache: &ChunkCache,
    opts: &DownloadOptions,
    progress: Option<ProgressHandle>,
) -> Result<DownloadReport> {
    cache.ensure_dirs()?;
    let started = Instant::now();

    let (manifest, default_base_url) = if manifest_source.starts_with("http://")
        || manifest_source.starts_with("https://")
    {
        let resp = opts.headers.apply(client.get(manifest_source)).send().await?;
        if !resp.status().is_success() {
            anyhow::bail!("failed fetching manifest: HTTP {}", resp.status());
        }
        let text = resp.text().await?;
        let m: ChunkManifest =
            serde_json::from_str(&text).context("invalid manifest JSON from URL")?;
        let parent = manifest_source
            .rsplit_once('/')
            .map(|(base, _)| format!("{}/", base));
        (m, parent)
    } else {
        let p = PathBuf::from(manifest_source);
        let m = ChunkManifest::load_from_file(&p)?;
        (m, None)
    };

    let base_url = manifest
        .base_url
        .clone()
        .or(default_base_url)
        .map(|s| s.trim_end_matches('/').to_string());

    let local_manifest_dir =
        if !manifest_source.starts_with("http://") && !manifest_source.starts_with("https://") {
            PathBuf::from(manifest_source)
                .parent()
                .map(PathBuf::from)
        } else {
            None
        };

    if let Some(ref p) = progress {
        if let Ok(mut n) = p.file_name.write() {
            *n = manifest.file_name.clone();
        }
        p.total_bytes.store(manifest.packed_size, Ordering::Relaxed);
        p.chunks_total
            .store(manifest.chunks.len(), Ordering::Relaxed);
        p.done_bytes.store(0, Ordering::Relaxed);
        p.chunks_done.store(0, Ordering::Relaxed);
        if let Ok(mut segs) = p.segments.write() {
            let mut offset = 0u64;
            *segs = manifest
                .chunks
                .iter()
                .map(|c| {
                    let s = SegmentSnapshot {
                        id: c.index,
                        start: offset,
                        end: offset + c.size.saturating_sub(1),
                        done: 0,
                        total: c.size,
                        status: "pending".to_string(),
                        retries: 0,
                        speed_mbps: 0.0,
                    };
                    offset += c.size;
                    s
                })
                .collect();
        }
    }

    let from_cache = Arc::new(AtomicUsize::new(0));
    let from_lan = Arc::new(AtomicUsize::new(0));
    let from_cloud = Arc::new(AtomicUsize::new(0));
    let downloaded_bytes = Arc::new(AtomicU64::new(0));

    let sem = Arc::new(tokio::sync::Semaphore::new(opts.concurrency.clamp(1, 32)));
    let mut join_set = JoinSet::new();

    for entry in manifest.chunks.clone() {
        if cache.has(&entry.sha256, Some(entry.size)) {
            if let Ok(data) = cache.read_chunk(&entry.sha256) {
                if sha256_bytes(&data).eq_ignore_ascii_case(&entry.sha256) {
                    from_cache.fetch_add(1, Ordering::Relaxed);
                    if let Some(ref p) = progress {
                        p.done_bytes.fetch_add(entry.size, Ordering::Relaxed);
                        p.chunks_done.fetch_add(1, Ordering::Relaxed);
                        p.set_segment_status(entry.index, "done", Some(entry.size), Some(0));
                    }
                    continue;
                }
            }
        }

        if let Some(ref dir) = local_manifest_dir {
            if is_safe_rel_filename(&entry.file_name) && is_valid_sha256(&entry.sha256) {
                let candidate = dir.join(&entry.file_name);
                if candidate.is_file() {
                    cache.copy_in_verified(&candidate, &entry.sha256)?;
                    from_cache.fetch_add(1, Ordering::Relaxed);
                    if let Some(ref p) = progress {
                        p.done_bytes.fetch_add(entry.size, Ordering::Relaxed);
                        p.chunks_done.fetch_add(1, Ordering::Relaxed);
                        p.set_segment_status(entry.index, "done", Some(entry.size), Some(0));
                    }
                    continue;
                }
            }
        }

        let client = client.clone();
        let cache = cache.clone();
        let sem = sem.clone();
        let lan_peer = opts.lan_peer_url.clone();
        let base_url = base_url.clone();
        let from_lan = from_lan.clone();
        let from_cloud = from_cloud.clone();
        let downloaded_bytes = downloaded_bytes.clone();
        let progress = progress.clone();
        let max_retries = opts.max_retries;
        let backoff_secs = opts.retry_backoff_secs.max(1);
        let headers = opts.headers.clone();

        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.unwrap();
            if let Some(ref p) = progress {
                if p.is_cancelled() {
                    anyhow::bail!("{}", CANCELLED_SENTINEL);
                }
                if p.is_paused() {
                    p.set_segment_status(entry.index, "paused", None, None);
                    anyhow::bail!("{}", PAUSED_SENTINEL);
                }
                p.set_segment_status(entry.index, "active", Some(0), Some(0));
            }

            if let Some(ref peer) = lan_peer {
                let peer_url = format!("{}/chunks/{}", peer.trim_end_matches('/'), entry.sha256);
                if let Ok(resp) = client
                    .get(&peer_url)
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(bytes) = resp.bytes().await {
                            if cache.put_verified(&entry.sha256, &bytes).is_ok() {
                                from_lan.fetch_add(1, Ordering::Relaxed);
                                downloaded_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                                if let Some(ref p) = progress {
                                    p.done_bytes
                                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                                    p.chunks_done.fetch_add(1, Ordering::Relaxed);
                                    p.set_segment_status(
                                        entry.index,
                                        "done",
                                        Some(bytes.len() as u64),
                                        Some(0),
                                    );
                                }
                                return Ok::<(), anyhow::Error>(());
                            }
                        }
                    }
                }
            }

            let base = base_url.ok_or_else(|| {
                anyhow::anyhow!(
                    "chunk {} ({}) missing locally and no base_url available",
                    entry.index,
                    entry.file_name
                )
            })?;
            let chunk_url = format!("{}/{}", base, entry.file_name);

            let mut attempt = 0u32;
            loop {
                if let Some(ref p) = progress {
                    if p.is_cancelled() {
                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                    }
                    if p.is_paused() {
                        p.set_segment_status(entry.index, "paused", None, Some(attempt));
                        anyhow::bail!("{}", PAUSED_SENTINEL);
                    }
                }
                match headers.apply(client.get(&chunk_url)).send().await {
                    Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                        Ok(bytes) => match cache.put_verified(&entry.sha256, &bytes) {
                            Ok(()) => {
                                from_cloud.fetch_add(1, Ordering::Relaxed);
                                downloaded_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                                if let Some(ref p) = progress {
                                    p.done_bytes
                                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                                    p.chunks_done.fetch_add(1, Ordering::Relaxed);
                                    p.set_segment_status(
                                        entry.index,
                                        "done",
                                        Some(bytes.len() as u64),
                                        Some(attempt),
                                    );
                                }
                                return Ok::<(), anyhow::Error>(());
                            }
                            Err(e) => {
                                attempt += 1;
                                if attempt > max_retries {
                                    return Err(e);
                                }
                            }
                        },
                        Err(e) => {
                            attempt += 1;
                            if attempt > max_retries {
                                return Err(e).with_context(|| {
                                    format!("failed reading chunk {} body", entry.index)
                                });
                            }
                        }
                    },
                    Ok(resp) => {
                        attempt += 1;
                        if attempt > max_retries {
                            anyhow::bail!(
                                "chunk {} HTTP {} from {}",
                                entry.index,
                                resp.status(),
                                chunk_url
                            );
                        }
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > max_retries {
                            return Err(e).with_context(|| {
                                format!("chunk {} failed after {} retries", entry.index, max_retries)
                            });
                        }
                    }
                }
                if let Some(ref p) = progress {
                    p.set_segment_status(entry.index, "retry", Some(0), Some(attempt));
                }
                let wait = Duration::from_secs((backoff_secs * attempt.min(6) as u64).min(15));
                if !interruptible_sleep(wait, progress.as_ref()).await {
                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                    }
                    anyhow::bail!("{}", PAUSED_SENTINEL);
                }
            }
        });
    }

    while let Some(res) = join_set.join_next().await {
        res.context("chunk worker panicked")??;
    }

    let (output_path, _, _) =
        unpack_manifest(&manifest, out_dir, local_manifest_dir.as_deref(), cache)?;
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let dl_bytes = downloaded_bytes.load(Ordering::Relaxed);
    let mbps = (dl_bytes as f64 * 8.0) / (elapsed * 1_000_000.0);

    let saved_manifest = cache
        .manifests_root()
        .join(format!("{}.manifest.json", sanitize_filename(&manifest.file_name)));
    let _ = manifest.save_to_file(&saved_manifest);

    Ok(DownloadReport {
        output_path: output_path.display().to_string(),
        file_name: manifest.file_name,
        total_bytes: manifest.original_size,
        downloaded_bytes: dl_bytes,
        chunks_total: manifest.chunks.len(),
        chunks_from_cache: from_cache.load(Ordering::Relaxed),
        chunks_from_lan: from_lan.load(Ordering::Relaxed),
        chunks_from_cloud: from_cloud.load(Ordering::Relaxed),
        elapsed_secs: elapsed,
        effective_mbps: mbps,
        used_parallel_ranges: opts.concurrency > 1,
        sha256: Some(manifest.original_sha256),
        hash_status: "verified".to_string(),
        etag: None,
        tuning_note: "Manifest verified (SHA-256)".to_string(),
    })
}

pub fn summarize_report(report: &DownloadReport) -> String {
    format!(
        "Saved {} ({}) | fetched {} in {:.2}s ({:.2} Mbps) | hash: {} | chunks: {} cache, {} LAN, {} cloud | {}",
        report.output_path,
        format_bytes(report.total_bytes),
        format_bytes(report.downloaded_bytes),
        report.elapsed_secs,
        report.effective_mbps,
        report.hash_status,
        report.chunks_from_cache,
        report.chunks_from_lan,
        report.chunks_from_cloud,
        report.tuning_note
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        extract::Request,
        http::{header, StatusCode},
        response::Response,
        routing::get,
        Router,
    };

    #[test]
    fn only_strong_opaque_tags_can_authorize_resume() {
        assert_eq!(clean_strong_etag("\"v1\"").as_deref(), Some("v1"));
        for invalid in ["v1", "W/\"version\"", "\"a b\"", "\"a\"b\"", "\"\"", ""] {
            assert_eq!(clean_strong_etag(invalid), None);
        }
    }

    #[test]
    fn content_disposition_and_url_filename_parsing() {
        assert_eq!(
            parse_content_disposition_filename("attachment; FILENAME=\"my%20file.zip\"").as_deref(),
            Some("my file.zip")
        );
        assert_eq!(
            parse_content_disposition_filename(
                "attachment; filename=fallback.bin; Filename*=UTF-8''hello%20world.mp4"
            )
            .as_deref(),
            Some("hello world.mp4")
        );
        assert_eq!(
            extract_name_from_url("https://example.com/dir/cool%20archive.tar.gz?sig=1#top")
                .as_deref(),
            Some("cool archive.tar.gz")
        );
    }

    #[test]
    fn validate_ranges_and_resume_coverage() {
        assert_eq!(parse_byte_range("bytes 5-9/10"), Some((5, 9, 10)));
        for invalid in ["bytes 4-3/10", "bytes 0-10/10", "bytes */10", "items 0-9/10"] {
            assert_eq!(parse_byte_range(invalid), None);
        }
        let mut state = RangeState {
            expected_sha256: None,
            url: String::new(), etag: None, total_size: 10,
            slices: vec![
                PersistedSlice { id: 1, start: 5, end: 9, cursor: 7 },
                PersistedSlice { id: 0, start: 0, end: 4, cursor: 5 },
            ],
        };
        assert!(state.covers_file(10));
        for start in [4, 6] {
            state.slices[0].start = start;
            assert!(!state.covers_file(10));
        }
        state.slices[0].start = 5;
        state.slices[0].cursor = 11;
        assert!(!state.covers_file(10));
    }

    #[tokio::test]
    async fn stalled_transfers_respond_to_pause_and_cancel() {
        use axum::body::Bytes;
        use tokio::time::timeout;

        let requested = Arc::new(tokio::sync::Notify::new());
        let signal = requested.clone();
        let app = Router::new().route("/slow.bin", get(move |req: Request| {
            let signal = signal.clone();
            async move {
                let size = 16 * 1024 * 1024;
                if req.method() == axum::http::Method::HEAD {
                    return Response::builder()
                        .header(header::CONTENT_LENGTH, size)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .body(Body::empty()).unwrap();
                }
                let mut response = Response::builder();
                if let Some(range) = req.headers().get(header::RANGE) {
                    let range = range.to_str().unwrap().trim_start_matches("bytes=");
                    response = response.status(206)
                        .header(header::CONTENT_RANGE, format!("bytes {range}/{size}"));
                }
                signal.notify_one();
                let stalled = futures_util::stream::pending::<std::io::Result<Bytes>>();
                response.body(Body::from_stream(stalled)).unwrap()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/slow.bin", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = std::env::temp_dir().join(format!("cb-stall-{}", uuid::Uuid::new_v4()));
        let client = build_http_client().unwrap();
        for concurrency in [1, 16] {
            for cancel in [false, true] {
                let directory = root.join(format!("{concurrency}-{cancel}"));
                let progress = ProgressHandle::new();
                let options = DownloadOptions { concurrency, expected_sha256: Some("0".repeat(64)), ..Default::default() };
                let transfer = download_direct(&client, &url, &directory, &options, Some(progress.clone()));
                tokio::pin!(transfer);
                tokio::select! {
                    result = &mut transfer => panic!("transfer exited early: {result:?}"),
                    _ = requested.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("no request"),
                }
                // Ignore notifications from previous parallel requests.
                let checkpoint = directory.join("slow.bin.cbstate.json");
                while !checkpoint.exists() {
                    tokio::select! {
                        result = &mut transfer => panic!("transfer exited early: {result:?}"),
                        _ = requested.notified() => {}
                        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("no checkpoint"),
                    }
                }
                if cancel { progress.cancel(); } else { progress.pause(); }
                let error = timeout(Duration::from_secs(2), transfer).await.unwrap().unwrap_err();
                assert_eq!(error.to_string(), if cancel { CANCELLED_SENTINEL } else { PAUSED_SENTINEL });
                assert_eq!(checkpoint.exists(), !cancel);
                assert!(!directory.join("slow.bin").exists());
                if cancel { assert!(!directory.join("slow.bin.part").exists()); }
            }
        }
        server.abort();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn speed_and_load_guide_selection() {
        let pool: Pool = Arc::new(std::sync::Mutex::new(vec![SourceLoad::default(), SourceLoad::default()]));
        let errors = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let a = Reservation::acquire(&pool, &errors, None);
        let b = Reservation::acquire(&pool, &errors, None);
        assert_eq!((a.1, b.1), (0, 1));
        a.record(100000, Duration::from_secs(1));
        b.record(500000, Duration::from_secs(1));
        drop((a,b));
        assert_eq!(Reservation::acquire(&pool, &errors, None).1, 1);
        errors[1].store(1, Ordering::Relaxed);
        assert_eq!(Reservation::acquire(&pool, &errors, None).1, 0);
    }

    #[tokio::test]
    async fn parallel_range_verified_and_bad_200_rejected() {
        let data: Vec<u8> = (0..1_600_000usize).map(|i| (i % 251) as u8).collect();
        let expected_sha = sha256_bytes(&data);
        let data_ok = Arc::new(data.clone());
        let data_bad = Arc::new(data);

        let d1 = data_ok.clone();
        let d2 = data_bad.clone();
        let app = Router::new()
            .route(
                "/ok.bin",
                get(move |req: Request| {
                    let bytes = d1.clone();
                    async move {
                        let len = bytes.len();
                        if let Some(rng) = req.headers().get(header::RANGE).and_then(|v| v.to_str().ok()) {
                            let spec = rng.strip_prefix("bytes=").unwrap_or("0-");
                            let mut parts = spec.split('-');
                            let s: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let e: usize = parts
                                .next()
                                .filter(|x| !x.is_empty())
                                .and_then(|x| x.parse().ok())
                                .unwrap_or(len - 1)
                                .min(len - 1);
                            Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                                .header(header::CONTENT_LENGTH, (e - s + 1).to_string())
                                .body(Body::from(bytes[s..=e].to_vec()))
                                .unwrap()
                        } else {
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(header::CONTENT_LENGTH, len.to_string())
                                .body(Body::from(bytes.as_ref().clone()))
                                .unwrap()
                        }
                    }
                }),
            )
            .route(
                "/bad200.bin",
                get(move |req: Request| {
                    let bytes = d2.clone();
                    async move {
                        let len = bytes.len();
                        let rng = req.headers().get(header::RANGE).and_then(|v| v.to_str().ok());
                        if rng == Some("bytes=0-0") {
                            Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::CONTENT_RANGE, format!("bytes 0-0/{}", len))
                                .header(header::CONTENT_LENGTH, "1")
                                .body(Body::from(vec![bytes[0]]))
                                .unwrap()
                        } else {
                            // Misbehaves by returning 200 OK instead of 206 Partial Content
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_LENGTH, len.to_string())
                                .body(Body::from(bytes.as_ref().clone()))
                                .unwrap()
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let out_dir = std::env::temp_dir().join(format!("cb_dl_test_{}", uuid::Uuid::new_v4().simple()));
        let client = build_http_client().unwrap();
        let opts = DownloadOptions {
            concurrency: 4,
            auto_tune: false,
            max_retries: 1,
            retry_backoff_secs: 1,
            expected_sha256: Some(expected_sha.clone()),
            output_name: Some("ok.bin".to_string()),
            ..Default::default()
        };
        let rep = download_direct(&client, &format!("http://{}/ok.bin", addr), &out_dir, &opts, None)
            .await
            .unwrap();
        assert_eq!(rep.hash_status, "verified");
        assert_eq!(rep.sha256.as_deref(), Some(expected_sha.as_str()));
        assert_eq!(rep.total_bytes, 1_600_000);

        let destination = out_dir.join("protected.bin");
        std::fs::write(&destination, b"previous").unwrap();
        for concurrency in [1, 4] {
            let invalid = DownloadOptions {
                concurrency,
                expected_sha256: Some("0".repeat(64)),
                output_name: Some("protected.bin".into()),
                ..Default::default()
            };
            let err = download_direct(&client, &format!("http://{addr}/ok.bin"), &out_dir, &invalid, None)
                .await.unwrap_err();
            assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");
            assert_eq!(std::fs::read(&destination).unwrap(), b"previous");
        }

        let bad_opts = DownloadOptions {
            concurrency: 4,
            auto_tune: false,
            max_retries: 0,
            retry_backoff_secs: 1,
            expected_sha256: Some(expected_sha.clone()),
            output_name: Some("bad200.bin".to_string()),
            ..Default::default()
        };
        let bad_res = download_direct(&client, &format!("http://{}/bad200.bin", addr), &out_dir, &bad_opts, None).await;
        assert!(bad_res.is_err(), "sub-range HTTP 200 OK must be rejected");

        srv.abort();
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}

