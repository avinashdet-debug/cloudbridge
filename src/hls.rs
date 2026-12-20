//! Native Rust downloader for standard, unencrypted, non-DRM HLS (`.m3u8`) streams.
//! Automatically selects the highest-bandwidth variant from master playlists,
//! refuses encrypted/DRM streams, downloads media segments in parallel with retries,
//! and merges them cleanly in exact sequence order.

use crate::downloader::{
    DownloadReport, ProgressHandle, RequestHeaders, SpeedLimiter, CANCELLED_SENTINEL,
    PAUSED_SENTINEL,
};
use crate::manifest::{sanitize_filename, sha256_bytes, write_atomic};
use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

pub fn is_restricted_host(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    const BLOCKED: &[&str] = &[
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
    BLOCKED
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{}", d)))
}

pub fn is_hls_url(url: &str) -> bool {
    let no_q = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    no_q.ends_with(".m3u8")
}

fn resolve_uri(base: &Url, rel: &str) -> Result<String> {
    let joined = base.join(rel.trim())?;
    Ok(joined.to_string())
}

fn parse_bandwidth(line: &str) -> u64 {
    if let Some(pos) = line.find("BANDWIDTH=") {
        let rest = &line[pos + "BANDWIDTH=".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(bw) = digits.parse::<u64>() {
            return bw;
        }
    }
    0
}

fn parse_map_uri(line: &str) -> Option<String> {
    let marker = "URI=\"";
    let pos = line.find(marker)?;
    let rest = &line[pos + marker.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

async fn sleep_interruptible(total: Duration, progress: Option<&ProgressHandle>) -> Result<()> {
    let deadline = Instant::now() + total;
    loop {
        if let Some(p) = progress {
            if p.is_cancelled() {
                anyhow::bail!("{}", CANCELLED_SENTINEL);
            }
            if p.is_paused() {
                anyhow::bail!("{}", PAUSED_SENTINEL);
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(());
        }
        tokio::time::sleep((deadline - now).min(Duration::from_millis(120))).await;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HlsResumeState {
    playlist_url: String,
    variant_url: String,
    file_name: String,
    total_segs: usize,
}

fn hls_resume_dir(out_dir: &Path, playlist_url: &str, file_name: &str) -> std::path::PathBuf {
    let key = sha256_bytes(format!("{}|{}", playlist_url, file_name).as_bytes());
    out_dir.join(format!(".cb_hls_{}", &key[..12]))
}

pub fn cleanup_hls_resume_dir(out_dir: &Path, playlist_url: &str, file_name: &str) {
    let d = hls_resume_dir(out_dir, playlist_url, file_name);
    if d.is_dir() {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn download_hls(
    client: &Client,
    playlist_url: &str,
    out_dir: &Path,
    output_name: Option<&str>,
    concurrency: usize,
    max_retries: u32,
    headers: &RequestHeaders,
    global_limiter: Option<Arc<SpeedLimiter>>,
    job_limiter: Option<Arc<SpeedLimiter>>,
    progress: Option<ProgressHandle>,
) -> Result<DownloadReport> {
    if is_restricted_host(playlist_url) {
        anyhow::bail!("This domain is excluded from CloudBridge HLS downloads.");
    }
    std::fs::create_dir_all(out_dir)?;
    let started = Instant::now();

    let mut current_url = playlist_url.to_string();
    let mut playlist_text = fetch_text(client, &current_url, headers).await?;

    // Follow master playlist to highest-bandwidth unencrypted variant (max 2 hops).
    for _ in 0..2 {
        for line in playlist_text.lines() {
            let l = line.trim();
            if l.starts_with("#EXT-X-KEY") && !l.contains("METHOD=NONE") {
                anyhow::bail!("Encrypted or DRM-protected HLS streams are not supported.");
            }
        }
        if !playlist_text.contains("#EXT-X-STREAM-INF") {
            break;
        }
        let base = Url::parse(&current_url)?;
        let lines: Vec<&str> = playlist_text.lines().collect();
        let mut best: Option<(u64, String)> = None;
        for i in 0..lines.len() {
            let l = lines[i].trim();
            if l.starts_with("#EXT-X-STREAM-INF") {
                let bw = parse_bandwidth(l);
                if let Some(next) = lines.iter().skip(i + 1).find(|s| {
                    let t = s.trim();
                    !t.is_empty() && !t.starts_with('#')
                }) {
                    if let Ok(u) = resolve_uri(&base, next) {
                        if best.as_ref().map(|(b, _)| bw > *b).unwrap_or(true) {
                            best = Some((bw, u));
                        }
                    }
                }
            }
        }
        let Some((_, variant_url)) = best else {
            anyhow::bail!("Master HLS playlist contains no playable variant URLs.");
        };
        if is_restricted_host(&variant_url) {
            anyhow::bail!("This domain is excluded from CloudBridge HLS downloads.");
        }
        current_url = variant_url;
        playlist_text = fetch_text(client, &current_url, headers).await?;
    }

    // Refuse encrypted / DRM-protected playlists cleanly.
    for line in playlist_text.lines() {
        let l = line.trim();
        if l.starts_with("#EXT-X-KEY") && !l.contains("METHOD=NONE") {
            anyhow::bail!("Encrypted or DRM-protected HLS streams are not supported.");
        }
    }

    let base = Url::parse(&current_url)?;
    let mut init_url: Option<String> = None;
    let mut segment_urls: Vec<String> = Vec::new();
    for line in playlist_text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with("#EXT-X-MAP:") {
            if let Some(uri) = parse_map_uri(l) {
                init_url = Some(resolve_uri(&base, &uri)?);
            }
            continue;
        }
        if l.starts_with('#') {
            continue;
        }
        segment_urls.push(resolve_uri(&base, l)?);
    }

    if segment_urls.is_empty() {
        anyhow::bail!("No media segments found in HLS playlist.");
    }

    let first_seg = segment_urls[0]
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_mp4 = init_url.is_some() || first_seg.ends_with(".m4s") || first_seg.ends_with(".mp4");
    let ext = if is_mp4 { "mp4" } else { "ts" };

    let raw_name = output_name
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_filename)
        .unwrap_or_else(|| format!("stream.{}", ext));
    let file_name = if raw_name.to_ascii_lowercase().ends_with(".m3u8") {
        format!("{}.{}", &raw_name[..raw_name.len() - 5], ext)
    } else if !raw_name.contains('.') {
        format!("{}.{}", raw_name, ext)
    } else {
        raw_name
    };

    let final_path = out_dir.join(&file_name);
    let tmp_dir = hls_resume_dir(out_dir, playlist_url, &file_name);
    std::fs::create_dir_all(&tmp_dir)?;

    let total_segs = segment_urls.len() + usize::from(init_url.is_some());
    let state = HlsResumeState {
        playlist_url: playlist_url.to_string(),
        variant_url: current_url.clone(),
        file_name: file_name.clone(),
        total_segs,
    };
    if let Ok(json) = serde_json::to_string(&state) {
        let _ = write_atomic(&tmp_dir.join("state.json"), json.as_bytes());
    }

    let mut work_items: Vec<(usize, String)> = Vec::with_capacity(total_segs);
    let mut offset = 0usize;
    if let Some(iu) = init_url {
        work_items.push((0, iu));
        offset = 1;
    }
    for (i, u) in segment_urls.into_iter().enumerate() {
        work_items.push((offset + i, u));
    }

    // Skip already-downloaded non-empty segments for exact segment-level resume.
    let mut already_done = 0usize;
    let mut already_bytes = 0u64;
    let mut pending_items = Vec::with_capacity(work_items.len());
    for (idx, u) in work_items {
        let seg_path = tmp_dir.join(format!("seg_{:06}.bin", idx));
        if let Ok(meta) = std::fs::metadata(&seg_path) {
            if meta.is_file() && meta.len() > 0 {
                already_done += 1;
                already_bytes += meta.len();
                continue;
            }
        }
        pending_items.push((idx, u));
    }

    if let Some(ref p) = progress {
        if let Ok(mut n) = p.file_name.write() {
            *n = file_name.clone();
        }
        if let Ok(mut sp) = p.save_path.write() {
            *sp = final_path.display().to_string();
        }
        p.resumable.store(true, Ordering::Relaxed);
        p.chunks_total.store(total_segs, Ordering::Relaxed);
        p.chunks_done.store(already_done, Ordering::Relaxed);
        p.done_bytes.store(already_bytes, Ordering::Relaxed);
        if already_done > 0 {
            p.set_tuning_note(&format!(
                "HLS resumed at {}/{} segments ({} threads)",
                already_done,
                total_segs,
                concurrency.clamp(1, 16)
            ));
        } else {
            p.set_tuning_note(&format!(
                "HLS {} segments ({} threads)",
                total_segs,
                concurrency.clamp(1, 16)
            ));
        }
    }

    let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 16)));
    let done_segs = Arc::new(AtomicUsize::new(already_done));
    let total_bytes = Arc::new(AtomicU64::new(already_bytes));
    let mut join_set = JoinSet::new();

    for (idx, seg_url) in pending_items {
        let client = client.clone();
        let headers = headers.clone();
        let sem = sem.clone();
        let tmp_path = tmp_dir.join(format!("seg_{:06}.bin", idx));
        let done_segs = done_segs.clone();
        let total_bytes = total_bytes.clone();
        let global_limiter = global_limiter.clone();
        let job_limiter = job_limiter.clone();
        let progress = progress.clone();

        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.unwrap();
            if let Some(ref p) = progress {
                if p.is_cancelled() {
                    anyhow::bail!("{}", CANCELLED_SENTINEL);
                }
                if p.is_paused() {
                    anyhow::bail!("{}", PAUSED_SENTINEL);
                }
            }
            let mut attempt = 0u32;
            loop {
                if let Some(ref p) = progress {
                    if p.is_cancelled() {
                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                    }
                    if p.is_paused() {
                        anyhow::bail!("{}", PAUSED_SENTINEL);
                    }
                }
                match headers
                    .apply(client.get(&seg_url).timeout(Duration::from_secs(20)))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                        Ok(bytes) => {
                            if bytes.is_empty() {
                                anyhow::bail!("segment {} returned empty body", idx);
                            }
                            let n = bytes.len() as u64;
                            if let Some(ref lim) = global_limiter {
                                if !lim.throttle(n, progress.as_ref()).await {
                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                    }
                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                }
                            }
                            if let Some(ref lim) = job_limiter {
                                if !lim.throttle(n, progress.as_ref()).await {
                                    if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                                    }
                                    anyhow::bail!("{}", PAUSED_SENTINEL);
                                }
                            }
                            write_atomic(&tmp_path, &bytes)?;
                            total_bytes.fetch_add(n, Ordering::Relaxed);
                            let dc = done_segs.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Some(ref p) = progress {
                                p.done_bytes.fetch_add(n, Ordering::Relaxed);
                                p.chunks_done.store(dc, Ordering::Relaxed);
                            }
                            return Ok::<(), anyhow::Error>(());
                        }
                        Err(e) => {
                            attempt += 1;
                            if attempt > max_retries {
                                return Err(e).with_context(|| format!("segment {} read failed", idx));
                            }
                        }
                    },
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_client_error() && status.as_u16() != 429 {
                            anyhow::bail!("segment {} HTTP {}", idx, status);
                        }
                        attempt += 1;
                        if attempt > max_retries {
                            anyhow::bail!("segment {} HTTP {}", idx, status);
                        }
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > max_retries {
                            return Err(e).with_context(|| format!("segment {} failed", idx));
                        }
                    }
                }
                sleep_interruptible(
                    Duration::from_millis(600 * attempt.min(5) as u64),
                    progress.as_ref(),
                )
                .await?;
            }
        });
    }

    let mut first_err: Option<anyhow::Error> = None;
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                    join_set.abort_all();
                }
            }
            Err(e) if e.is_cancelled() => {}
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(anyhow::anyhow!("HLS worker panicked: {}", e));
                    join_set.abort_all();
                }
            }
        }
    }

    if let Some(err) = first_err {
        let msg = err.to_string();
        // Clean resume dir ONLY on cancel; keep completed segments on pause/error so Resume picks up!
        if msg.contains(CANCELLED_SENTINEL) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
        return Err(err);
    }

    // Merge segments in strict sequence order atomically.
    let merge_id = uuid::Uuid::new_v4().simple().to_string();
    let tmp_out = out_dir.join(format!("{}.{}.merging.tmp", file_name, &merge_id[..8]));
    let mut merged = std::fs::File::create(&tmp_out)?;
    for idx in 0..total_segs {
        let seg_path = tmp_dir.join(format!("seg_{:06}.bin", idx));
        let mut src = std::fs::File::open(&seg_path)?;
        std::io::copy(&mut src, &mut merged)?;
    }
    merged.flush()?;
    drop(merged);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&tmp_out, &final_path)?;

    let bytes = total_bytes.load(Ordering::Relaxed);
    let fetched = bytes.saturating_sub(already_bytes);
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let mbps = (fetched as f64 * 8.0) / (elapsed * 1_000_000.0);

    Ok(DownloadReport {
        output_path: final_path.display().to_string(),
        file_name,
        total_bytes: bytes,
        downloaded_bytes: fetched,
        chunks_total: total_segs,
        chunks_from_cache: already_done,
        chunks_from_lan: 0,
        chunks_from_cloud: total_segs.saturating_sub(already_done),
        elapsed_secs: elapsed,
        effective_mbps: mbps,
        used_parallel_ranges: true,
        sha256: None,
        hash_status: "skipped".to_string(),
        etag: None,
        tuning_note: if already_done > 0 {
            format!("HLS resumed & merged ({}/{} reused)", already_done, total_segs)
        } else {
            format!("HLS merged ({} segments)", total_segs)
        },
    })
}

async fn fetch_text(client: &Client, url: &str, headers: &RequestHeaders) -> Result<String> {
    let resp = headers
        .apply(client.get(url).timeout(Duration::from_secs(15)))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("HLS playlist returned HTTP {}", resp.status());
    }
    Ok(resp.text().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    #[tokio::test]
    async fn hls_master_fmp4_resume_drm_and_blocked_hosts() {
        let seg1_hits = Arc::new(AtomicUsize::new(0));
        let s1h = seg1_hits.clone();
        let seg1 = Arc::new(b"HLS_SEG_ONE_BYTES".to_vec());
        let seg2 = Arc::new(b"HLS_SEG_TWO_BYTES".to_vec());
        let init = Arc::new(b"INIT_MP4_HDR".to_vec());
        let m4s1 = Arc::new(b"FMP4_CHUNK".to_vec());

        let s1 = seg1.clone();
        let s2 = seg2.clone();
        let ii = init.clone();
        let m1 = m4s1.clone();

        let app = Router::new()
            .route(
                "/master.m3u8",
                get(|| async { "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=900\nhigh.m3u8\n" }),
            )
            .route(
                "/high.m3u8",
                get(|| async { "#EXTM3U\n#EXTINF:1,\nseg1.ts\n#EXTINF:1,\nseg2.ts\n#EXT-X-ENDLIST\n" }),
            )
            .route(
                "/seg1.ts",
                get(move || {
                    let b = s1.clone();
                    let h = s1h.clone();
                    async move {
                        h.fetch_add(1, Ordering::Relaxed);
                        b.as_ref().clone()
                    }
                }),
            )
            .route(
                "/seg2.ts",
                get(move || {
                    let b = s2.clone();
                    async move { b.as_ref().clone() }
                }),
            )
            .route(
                "/fmp4.m3u8",
                get(|| async { "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\np1.m4s\n#EXT-X-ENDLIST\n" }),
            )
            .route(
                "/init.mp4",
                get(move || {
                    let b = ii.clone();
                    async move { b.as_ref().clone() }
                }),
            )
            .route(
                "/p1.m4s",
                get(move || {
                    let b = m1.clone();
                    async move { b.as_ref().clone() }
                }),
            )
            .route(
                "/enc.m3u8",
                get(|| async { "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://example.com/k\"\n#EXTINF:1,\nseg1.ts\n#EXT-X-ENDLIST\n" }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let out_dir = std::env::temp_dir().join(format!("cb_hls_test_{}", uuid::Uuid::new_v4().simple()));
        let client = Client::new();
        let hdrs = RequestHeaders::default();

        // 1. Restricted host guard
        assert!(is_restricted_host("https://www.youtube.com/watch.m3u8"));
        assert!(is_restricted_host("https://www.netflix.com/a.m3u8"));
        assert!(download_hls(&client, "https://www.youtube.com/x.m3u8", &out_dir, None, 2, 0, &hdrs, None, None, None).await.is_err());

        // 2. Encrypted playlist rejected
        let enc = download_hls(&client, &format!("http://{}/enc.m3u8", addr), &out_dir, None, 2, 0, &hdrs, None, None, None).await;
        assert!(enc.unwrap_err().to_string().contains("Encrypted"));

        // 3. Resumable HLS: pre-seed seg_000000.bin and verify seg1.ts is NOT re-downloaded!
        let master_url = format!("http://{}/master.m3u8", addr);
        let rdir = hls_resume_dir(&out_dir, &master_url, "resumed.ts");
        std::fs::create_dir_all(&rdir).unwrap();
        std::fs::write(rdir.join("seg_000000.bin"), seg1.as_ref()).unwrap();

        let rep = download_hls(&client, &master_url, &out_dir, Some("resumed.m3u8"), 2, 0, &hdrs, None, None, None).await.unwrap();
        assert_eq!(rep.file_name, "resumed.ts");
        assert_eq!(rep.chunks_from_cache, 1);
        assert_eq!(seg1_hits.load(Ordering::Relaxed), 0, "pre-saved segment must be skipped on resume");
        let mut expected = seg1.as_ref().clone();
        expected.extend_from_slice(seg2.as_ref());
        assert_eq!(std::fs::read(&rep.output_path).unwrap(), expected);
        assert!(!rdir.exists(), "resume dir must be cleaned up after completion");

        // 4. fMP4 init + m4s
        let fmp4_rep = download_hls(&client, &format!("http://{}/fmp4.m3u8", addr), &out_dir, Some("clip.m3u8"), 2, 0, &hdrs, None, None, None).await.unwrap();
        assert_eq!(fmp4_rep.file_name, "clip.mp4");
        let mut expected_f = init.as_ref().clone();
        expected_f.extend_from_slice(m4s1.as_ref());
        assert_eq!(std::fs::read(&fmp4_rep.output_path).unwrap(), expected_f);

        srv.abort();
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
