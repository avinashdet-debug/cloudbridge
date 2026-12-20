//! Native pure-Rust downloader for standard, unencrypted, non-DRM MPEG-DASH (`.mpd`) streams.
//! Selects the highest-bandwidth video & audio representations, refuses DRM `<ContentProtection>`,
//! blocks excluded hosts, downloads segments in parallel with exact segment-level resume,
//! and muxes video + audio into a single `.mp4` automatically when FFmpeg is available.

use crate::downloader::{
    DownloadReport, ProgressHandle, RequestHeaders, SpeedLimiter, CANCELLED_SENTINEL,
    PAUSED_SENTINEL,
};
use crate::manifest::{sanitize_filename, sha256_bytes, write_atomic};
use anyhow::{Context, Result};
use reqwest::Client;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

pub fn is_dash_url(url: &str) -> bool {
    let no_q = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    no_q.ends_with(".mpd")
}

fn dash_resume_dir(out_dir: &Path, mpd_url: &str, file_name: &str) -> PathBuf {
    let key = sha256_bytes(format!("dash|{}|{}", mpd_url, file_name).as_bytes());
    out_dir.join(format!(".cb_dash_{}", &key[..12]))
}

pub fn cleanup_dash_resume_dir(out_dir: &Path, mpd_url: &str, file_name: &str) {
    let d = dash_resume_dir(out_dir, mpd_url, file_name);
    if d.is_dir() {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[derive(Debug, Clone)]
struct TrackPlan {
    kind: &'static str, // "video" | "audio"
    init_url: Option<String>,
    segment_urls: Vec<String>,
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let key = format!("{}={}", attr, quote);
        if let Some(pos) = tag.find(&key) {
            let rest = &tag[pos + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(xml_unescape(&rest[..end]));
            }
        }
    }
    None
}

fn extract_blocks<'a>(xml: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let needle = format!("<{}", tag);
    let close = format!("</{}>", tag);
    let mut out = Vec::new();
    let mut offset = 0usize;
    while let Some(rel) = xml[offset..].find(&needle) {
        let start = offset + rel;
        let after_name = start + needle.len();
        let next = xml[after_name..].chars().next();
        if !matches!(next, Some('>' | '/' | ' ' | '\t' | '\r' | '\n')) {
            offset = after_name;
            continue;
        }
        let Some(gt_rel) = xml[start..].find('>') else {
            break;
        };
        let open_end = start + gt_rel + 1;
        let open_tag = &xml[start..open_end];
        if open_tag.trim_end().ends_with("/>") {
            out.push((open_tag, ""));
            offset = open_end;
            continue;
        }
        let Some(close_rel) = xml[open_end..].find(&close) else {
            break;
        };
        let body = &xml[open_end..open_end + close_rel];
        out.push((open_tag, body));
        offset = open_end + close_rel + close.len();
    }
    out
}

fn extract_first_tag_text(xml: &str, tag: &str) -> Option<String> {
    extract_blocks(xml, tag)
        .into_iter()
        .next()
        .map(|(_, b)| xml_unescape(b.trim()))
}

fn parse_iso_duration_secs(s: &str) -> Option<f64> {
    let s = s.trim();
    let rest = s.strip_prefix("PT")?;
    let mut total = 0.0f64;
    let mut num = String::new();
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else {
            let v: f64 = num.parse().ok()?;
            num.clear();
            match ch {
                'H' | 'h' => total += v * 3600.0,
                'M' | 'm' => total += v * 60.0,
                'S' | 's' => total += v,
                _ => return None,
            }
        }
    }
    if total > 0.0 {
        Some(total)
    } else {
        None
    }
}

fn apply_template(tpl: &str, rep_id: &str, bw: u64, num: Option<u64>, time: Option<u64>) -> String {
    let mut out = tpl
        .replace("$RepresentationID$", rep_id)
        .replace("$Bandwidth$", &bw.to_string());
    if let Some(n) = num {
        out = replace_formatted_var(&out, "Number", n);
    }
    if let Some(t) = time {
        out = replace_formatted_var(&out, "Time", t);
    }
    out
}

fn replace_formatted_var(input: &str, name: &str, val: u64) -> String {
    let mut out = input.replace(&format!("${}$", name), &val.to_string());
    let prefix = format!("${}%0", name);
    while let Some(pos) = out.find(&prefix) {
        let rest = &out[pos + prefix.len()..];
        let Some(end) = rest.find("d$") else {
            break;
        };
        let width: usize = rest[..end].parse().unwrap_or(0);
        let formatted = format!("{:0width$}", val, width = width);
        let full_end = pos + prefix.len() + end + 2;
        out.replace_range(pos..full_end, &formatted);
    }
    out
}

fn resolve_base(base: &Url, maybe_rel: &str) -> Result<Url> {
    if maybe_rel.is_empty() {
        return Ok(base.clone());
    }
    Ok(base.join(maybe_rel)?)
}

fn build_track_from_template(
    base: &Url,
    tpl_tag: &str,
    tpl_body: &str,
    rep_id: &str,
    bw: u64,
    total_duration_secs: Option<f64>,
) -> Result<TrackPlan> {
    let init_url = extract_attr(tpl_tag, "initialization").map(|t| {
        let applied = apply_template(&t, rep_id, bw, None, None);
        base.join(&applied).map(|u| u.to_string()).unwrap_or(applied)
    });
    let media_tpl = extract_attr(tpl_tag, "media")
        .ok_or_else(|| anyhow::anyhow!("DASH SegmentTemplate missing media attribute"))?;
    let timescale = extract_attr(tpl_tag, "timescale")
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|&v| v > 0.0)
        .unwrap_or(1.0);
    let start_num = extract_attr(tpl_tag, "startNumber")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);

    let mut urls = Vec::new();
    let timelines = extract_blocks(tpl_body, "SegmentTimeline");
    if let Some((_, tl_body)) = timelines.into_iter().next() {
        let mut cur_time = 0u64;
        let mut cur_num = start_num;
        for (s_tag, _) in extract_blocks(tl_body, "S") {
            if let Some(t) = extract_attr(s_tag, "t").and_then(|v| v.parse::<u64>().ok()) {
                cur_time = t;
            }
            let d = extract_attr(s_tag, "d")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let r = extract_attr(s_tag, "r")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            if r < 0 {
                anyhow::bail!("Open-ended live DASH SegmentTimeline is not supported.");
            }
            let count = (r as u64).saturating_add(1).min(5000);
            for _ in 0..count {
                let rel = apply_template(&media_tpl, rep_id, bw, Some(cur_num), Some(cur_time));
                urls.push(base.join(&rel)?.to_string());
                cur_time = cur_time.saturating_add(d);
                cur_num = cur_num.saturating_add(1);
            }
        }
    } else {
        let seg_dur = extract_attr(tpl_tag, "duration")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|&v| v > 0.0)
            .ok_or_else(|| anyhow::anyhow!("DASH SegmentTemplate missing duration/SegmentTimeline"))?;
        let mpd_dur = total_duration_secs
            .ok_or_else(|| anyhow::anyhow!("DASH MPD missing mediaPresentationDuration"))?;
        let count = ((mpd_dur * timescale) / seg_dur).ceil().clamp(1.0, 5000.0) as u64;
        for i in 0..count {
            let rel = apply_template(&media_tpl, rep_id, bw, Some(start_num + i), None);
            urls.push(base.join(&rel)?.to_string());
        }
    }

    Ok(TrackPlan {
        kind: "video",
        init_url,
        segment_urls: urls,
    })
}

fn parse_mpd(mpd_url: &str, xml: &str) -> Result<Vec<TrackPlan>> {
    if xml.contains("<ContentProtection") || xml.contains("contentprotection") {
        anyhow::bail!("Encrypted or DRM-protected DASH streams are not supported.");
    }
    let root_url = Url::parse(mpd_url)?;
    let mpd_tag = extract_blocks(xml, "MPD")
        .into_iter()
        .next()
        .map(|(t, _)| t)
        .unwrap_or("");
    let total_duration = extract_attr(mpd_tag, "mediaPresentationDuration")
        .and_then(|s| parse_iso_duration_secs(&s));
    let mpd_base = match extract_first_tag_text(xml, "BaseURL") {
        Some(rel) => resolve_base(&root_url, &rel)?,
        None => root_url.clone(),
    };

    let mut best_video: Option<(u64, TrackPlan)> = None;
    let mut best_audio: Option<(u64, TrackPlan)> = None;

    for (as_tag, as_body) in extract_blocks(xml, "AdaptationSet") {
        let as_mime = extract_attr(as_tag, "mimeType").unwrap_or_default().to_ascii_lowercase();
        let as_type = extract_attr(as_tag, "contentType").unwrap_or_default().to_ascii_lowercase();
        let as_tpl = extract_blocks(as_body, "SegmentTemplate").into_iter().next();

        for (rep_tag, rep_body) in extract_blocks(as_body, "Representation") {
            let rep_id = extract_attr(rep_tag, "id").unwrap_or_default();
            let bw = extract_attr(rep_tag, "bandwidth")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let mime = extract_attr(rep_tag, "mimeType")
                .unwrap_or_else(|| as_mime.clone())
                .to_ascii_lowercase();
            let kind = if as_type == "audio" || mime.starts_with("audio/") {
                "audio"
            } else if as_type == "video" || mime.starts_with("video/") || as_type.is_empty() {
                "video"
            } else {
                continue;
            };

            let rep_base = match extract_first_tag_text(rep_body, "BaseURL") {
                Some(rel) => resolve_base(&mpd_base, &rel)?,
                None => mpd_base.clone(),
            };

            let rep_tpl = extract_blocks(rep_body, "SegmentTemplate")
                .into_iter()
                .next()
                .or(as_tpl);

            let plan = if let Some((tpl_tag, tpl_body)) = rep_tpl {
                let mut tr = build_track_from_template(
                    &rep_base,
                    tpl_tag,
                    tpl_body,
                    &rep_id,
                    bw,
                    total_duration,
                )?;
                tr.kind = kind;
                tr
            } else if let Some((_, sl_body)) = extract_blocks(rep_body, "SegmentList").into_iter().next() {
                let init_url = extract_blocks(sl_body, "Initialization")
                    .into_iter()
                    .next()
                    .and_then(|(t, _)| extract_attr(t, "sourceURL"))
                    .and_then(|rel| rep_base.join(&rel).ok())
                    .map(|u| u.to_string());
                let segs: Vec<String> = extract_blocks(sl_body, "SegmentURL")
                    .into_iter()
                    .filter_map(|(t, _)| extract_attr(t, "media"))
                    .filter_map(|rel| rep_base.join(&rel).ok())
                    .map(|u| u.to_string())
                    .collect();
                if segs.is_empty() {
                    continue;
                }
                TrackPlan {
                    kind,
                    init_url,
                    segment_urls: segs,
                }
            } else if extract_first_tag_text(rep_body, "BaseURL").is_some() {
                TrackPlan {
                    kind,
                    init_url: None,
                    segment_urls: vec![rep_base.to_string()],
                }
            } else {
                continue;
            };

            if kind == "video" {
                if best_video.as_ref().map(|(b, _)| bw >= *b).unwrap_or(true) {
                    best_video = Some((bw, plan));
                }
            } else if best_audio.as_ref().map(|(b, _)| bw >= *b).unwrap_or(true) {
                best_audio = Some((bw, plan));
            }
        }
    }

    let mut tracks = Vec::new();
    if let Some((_, v)) = best_video {
        tracks.push(v);
    }
    if let Some((_, a)) = best_audio {
        tracks.push(a);
    }
    if tracks.is_empty() {
        anyhow::bail!("No playable non-DRM video/audio representations found in DASH MPD.");
    }
    Ok(tracks)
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

#[allow(clippy::too_many_arguments)]
pub async fn download_dash(
    client: &Client,
    mpd_url: &str,
    out_dir: &Path,
    output_name: Option<&str>,
    concurrency: usize,
    max_retries: u32,
    headers: &RequestHeaders,
    global_limiter: Option<Arc<SpeedLimiter>>,
    job_limiter: Option<Arc<SpeedLimiter>>,
    progress: Option<ProgressHandle>,
) -> Result<DownloadReport> {
    if crate::hls::is_restricted_host(mpd_url) {
        anyhow::bail!("This domain is excluded from CloudBridge DASH downloads.");
    }
    let resp = headers
        .apply(client.get(mpd_url).timeout(Duration::from_secs(15)))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("DASH manifest returned HTTP {}", resp.status());
    }
    let xml = resp.text().await?;
    let tracks = parse_mpd(mpd_url, &xml)?;

    let raw_name = output_name
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_filename)
        .unwrap_or_else(|| "dash_stream.mp4".to_string());
    let file_name = if raw_name.to_ascii_lowercase().ends_with(".mpd") {
        format!("{}.mp4", &raw_name[..raw_name.len() - 4])
    } else if !raw_name.contains('.') {
        format!("{}.mp4", raw_name)
    } else {
        raw_name
    };

    std::fs::create_dir_all(out_dir)?;
    let started = Instant::now();
    let final_path = out_dir.join(&file_name);
    let tmp_dir = dash_resume_dir(out_dir, mpd_url, &file_name);
    std::fs::create_dir_all(&tmp_dir)?;

    let mut total_segs = 0usize;
    let mut work: Vec<(String, usize, String)> = Vec::new();
    for tr in &tracks {
        let mut idx = 0usize;
        if let Some(ref iu) = tr.init_url {
            work.push((tr.kind.to_string(), idx, iu.clone()));
            idx += 1;
        }
        for su in &tr.segment_urls {
            work.push((tr.kind.to_string(), idx, su.clone()));
            idx += 1;
        }
        total_segs += idx;
    }

    let mut already_done = 0usize;
    let mut already_bytes = 0u64;
    let mut pending = Vec::with_capacity(work.len());
    for (kind, idx, url) in work {
        let p = tmp_dir.join(format!("{}_{:06}.bin", kind, idx));
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.is_file() && meta.len() > 0 {
                already_done += 1;
                already_bytes += meta.len();
                continue;
            }
        }
        pending.push((kind, idx, url, p));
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
        p.set_tuning_note(&format!(
            "DASH {} track(s), {} segments ({} threads)",
            tracks.len(),
            total_segs,
            concurrency.clamp(1, 16)
        ));
    }

    let sem = Arc::new(Semaphore::new(concurrency.clamp(1, 16)));
    let done_segs = Arc::new(AtomicUsize::new(already_done));
    let total_bytes = Arc::new(AtomicU64::new(already_bytes));
    let mut join_set = JoinSet::new();

    for (_kind, idx, seg_url, tmp_path) in pending {
        let client = client.clone();
        let headers = headers.clone();
        let sem = sem.clone();
        let done_segs = done_segs.clone();
        let total_bytes = total_bytes.clone();
        let global_limiter = global_limiter.clone();
        let job_limiter = job_limiter.clone();
        let progress = progress.clone();

        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.unwrap();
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
                                anyhow::bail!("DASH segment {} returned empty body", idx);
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
                                return Err(e).with_context(|| format!("DASH segment {} failed", idx));
                            }
                        }
                    },
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_client_error() && status.as_u16() != 429 {
                            anyhow::bail!("DASH segment {} HTTP {}", idx, status);
                        }
                        attempt += 1;
                        if attempt > max_retries {
                            anyhow::bail!("DASH segment {} HTTP {}", idx, status);
                        }
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > max_retries {
                            return Err(e).with_context(|| format!("DASH segment {} failed", idx));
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
                    first_err = Some(anyhow::anyhow!("DASH worker panicked: {}", e));
                    join_set.abort_all();
                }
            }
        }
    }

    if let Some(err) = first_err {
        if err.to_string().contains(CANCELLED_SENTINEL) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
        return Err(err);
    }

    // Merge each track in exact sequence order.
    let mut track_files: Vec<(&'static str, PathBuf)> = Vec::new();
    for tr in &tracks {
        let count = tr.segment_urls.len() + usize::from(tr.init_url.is_some());
        let merged_path = tmp_dir.join(format!("{}_merged.mp4", tr.kind));
        let mut f = std::fs::File::create(&merged_path)?;
        for idx in 0..count {
            let seg = tmp_dir.join(format!("{}_{:06}.bin", tr.kind, idx));
            let mut src = std::fs::File::open(&seg)?;
            std::io::copy(&mut src, &mut f)?;
        }
        f.flush()?;
        track_files.push((tr.kind, merged_path));
    }

    let mut note = format!("DASH merged ({} segments)", total_segs);
    if track_files.len() == 2 {
        let v_path = &track_files[0].1;
        let a_path = &track_files[1].1;
        if crate::postprocess::mux_video_audio(v_path, a_path, &final_path).is_ok() {
            note = format!("DASH muxed V+A via FFmpeg ({} segments)", total_segs);
        } else {
            // FFmpeg absent: preserve both clean tracks without losing audio!
            let stem = Path::new(&file_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("dash_stream");
            let audio_out = out_dir.join(format!("{}.audio.m4a", stem));
            if final_path.exists() {
                let _ = std::fs::remove_file(&final_path);
            }
            if audio_out.exists() {
                let _ = std::fs::remove_file(&audio_out);
            }
            std::fs::rename(v_path, &final_path)?;
            std::fs::rename(a_path, &audio_out)?;
            note = "DASH saved video + .audio.m4a (install FFmpeg to auto-mux)".to_string();
        }
    } else {
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&track_files[0].1, &final_path)?;
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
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
        tuning_note: note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    #[test]
    fn parses_segment_timeline_and_rejects_drm() {
        let mpd = r#"<MPD mediaPresentationDuration="PT4S">
          <Period>
            <AdaptationSet mimeType="video/mp4">
              <SegmentTemplate initialization="v_init_$RepresentationID$.mp4" media="v_$RepresentationID$_$Number%03d$.m4s" timescale="1000" startNumber="1">
                <SegmentTimeline><S t="0" d="2000" r="1"/></SegmentTimeline>
              </SegmentTemplate>
              <Representation id="low" bandwidth="400000"/>
              <Representation id="high" bandwidth="2000000"/>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        let tracks = parse_mpd("https://example.com/stream/manifest.mpd", mpd).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].init_url.as_deref(), Some("https://example.com/stream/v_init_high.mp4"));
        assert_eq!(
            tracks[0].segment_urls,
            vec![
                "https://example.com/stream/v_high_001.m4s",
                "https://example.com/stream/v_high_002.m4s",
            ]
        );

        let drm_mpd = r#"<MPD><Period><AdaptationSet><ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/></AdaptationSet></Period></MPD>"#;
        assert!(parse_mpd("https://example.com/drm.mpd", drm_mpd).is_err());
    }

    #[tokio::test]
    async fn dash_resumes_and_merges_segments() {
        let seg1_hits = Arc::new(AtomicUsize::new(0));
        let s1h = seg1_hits.clone();
        let app = Router::new()
            .route(
                "/clip.mpd",
                get(|| async {
                    r#"<MPD mediaPresentationDuration="PT4S"><Period>
                      <AdaptationSet mimeType="video/mp4">
                        <SegmentTemplate initialization="init.mp4" media="seg_$Number$.m4s" timescale="1" duration="2" startNumber="1"/>
                        <Representation id="v1" bandwidth="1000000"/>
                      </AdaptationSet>
                    </Period></MPD>"#
                }),
            )
            .route("/init.mp4", get(|| async { b"INIT".to_vec() }))
            .route(
                "/seg_1.m4s",
                get(move || {
                    let h = s1h.clone();
                    async move {
                        h.fetch_add(1, Ordering::Relaxed);
                        b"AAA".to_vec()
                    }
                }),
            )
            .route("/seg_2.m4s", get(|| async { b"BBB".to_vec() }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let out_dir = std::env::temp_dir().join(format!("cb_dash_test_{}", uuid::Uuid::new_v4().simple()));
        let mpd_url = format!("http://{}/clip.mpd", addr);
        let rdir = dash_resume_dir(&out_dir, &mpd_url, "clip.mp4");
        std::fs::create_dir_all(&rdir).unwrap();
        std::fs::write(rdir.join("video_000001.bin"), b"AAA").unwrap();

        let rep = download_dash(&Client::new(), &mpd_url, &out_dir, Some("clip.mpd"), 2, 0, &RequestHeaders::default(), None, None, None)
            .await
            .unwrap();
        assert_eq!(rep.file_name, "clip.mp4");
        assert_eq!(rep.chunks_from_cache, 1);
        assert_eq!(seg1_hits.load(Ordering::Relaxed), 0);
        assert_eq!(std::fs::read(&rep.output_path).unwrap(), b"INITAAABBB");
        assert!(!rdir.exists());

        srv.abort();
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
