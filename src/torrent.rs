//! Optional pure-Rust BitTorrent / `magnet:` engine powered by `librqbit`
//! (compile with `--features torrent`). Intended for legal, open-source downloads
//! such as Linux ISOs, public datasets, and Creative Commons media.

use crate::downloader::ProgressHandle;
use std::path::Path;

pub fn is_magnet_or_torrent(target: &str) -> bool {
    let t = target.trim();
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("magnet:?") {
        return true;
    }
    let no_q = lower.split(['?', '#']).next().unwrap_or(&lower);
    no_q.ends_with(".torrent")
}

pub fn torrent_engine_enabled() -> bool {
    cfg!(feature = "torrent")
}

pub fn guess_magnet_name(uri: &str) -> String {
    if let Some(pos) = uri.find("dn=") {
        let rest = &uri[pos + 3..];
        let val = rest.split('&').next().unwrap_or(rest).replace('+', " ");
        let decoded = crate::manifest::percent_decode(&val);
        if !decoded.trim().is_empty() {
            return crate::manifest::sanitize_filename(&decoded);
        }
    }
    "torrent-download".to_string()
}

#[cfg(feature = "torrent")]
mod imp {
    use super::*;
    use crate::downloader::{DownloadReport, CANCELLED_SENTINEL, PAUSED_SENTINEL};
    use anyhow::{Context, Result};
    use librqbit::api::TorrentIdOrHash;
    use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, Session};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    pub async fn download_torrent(
        target: &str,
        out_dir: &Path,
        progress: Option<ProgressHandle>,
    ) -> Result<DownloadReport> {
        std::fs::create_dir_all(out_dir)?;
        let started = Instant::now();
        let session = Session::new(out_dir.to_path_buf())
            .await
            .context("failed initializing BitTorrent session")?;

        let opts = AddTorrentOptions {
            overwrite: true,
            ..Default::default()
        };
        let resp = session
            .add_torrent(AddTorrent::from_url(target), Some(opts))
            .await
            .context("failed adding magnet/torrent")?;

        let (tid, handle) = match resp {
            AddTorrentResponse::Added(id, h) | AddTorrentResponse::AlreadyManaged(id, h) => (id, h),
            AddTorrentResponse::ListOnly(_) => anyhow::bail!("unexpected list-only response"),
        };

        let mut file_name = handle
            .name()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| guess_magnet_name(target));

        if let Some(ref p) = progress {
            p.resumable.store(true, Ordering::Relaxed);
            if let Ok(mut n) = p.file_name.write() {
                *n = file_name.clone();
            }
            if let Ok(mut sp) = p.save_path.write() {
                *sp = out_dir.join(&file_name).display().to_string();
            }
            p.set_tuning_note("BitTorrent P2P (DHT + peers)");
        }

        loop {
            if let Some(ref p) = progress {
                if p.is_cancelled() {
                    let _ = session.delete(TorrentIdOrHash::Id(tid), true).await;
                    anyhow::bail!("{}", CANCELLED_SENTINEL);
                }
                if p.is_paused() {
                    let _ = session.pause(&handle).await;
                    anyhow::bail!("{}", PAUSED_SENTINEL);
                }
            }

            if let Some(n) = handle.name() {
                if !n.trim().is_empty() && n != file_name {
                    file_name = n;
                    if let Some(ref p) = progress {
                        if let Ok(mut fn_w) = p.file_name.write() {
                            *fn_w = file_name.clone();
                        }
                        if let Ok(mut sp_w) = p.save_path.write() {
                            *sp_w = out_dir.join(&file_name).display().to_string();
                        }
                    }
                }
            }

            let stats = handle.stats();
            if let Some(err) = stats.error {
                anyhow::bail!("torrent error: {}", err);
            }
            if let Some(ref p) = progress {
                p.total_bytes.store(stats.total_bytes, Ordering::Relaxed);
                p.done_bytes.store(stats.progress_bytes, Ordering::Relaxed);
                if let Some(ref live) = stats.live {
                    let peers = live.snapshot.peer_stats.live;
                    p.set_tuning_note(&format!(
                        "BitTorrent · {} peers · {:.1} Mbps",
                        peers, live.download_speed.mbps
                    ));
                    p.active_threads_target.store(peers.max(1) as usize, Ordering::Relaxed);
                }
            }

            if stats.finished {
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let total = stats.total_bytes;
                let mbps = (total as f64 * 8.0) / (elapsed * 1_000_000.0);
                let _ = session.pause(&handle).await;
                return Ok(DownloadReport {
                    output_path: out_dir.join(&file_name).display().to_string(),
                    file_name,
                    total_bytes: total,
                    downloaded_bytes: total,
                    chunks_total: 1,
                    chunks_from_cache: 0,
                    chunks_from_lan: 0,
                    chunks_from_cloud: 1,
                    elapsed_secs: elapsed,
                    effective_mbps: mbps,
                    used_parallel_ranges: false,
                    sha256: None,
                    hash_status: "verified".to_string(),
                    etag: None,
                    tuning_note: "BitTorrent piece hashes verified".to_string(),
                });
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

#[cfg(feature = "torrent")]
pub use imp::download_torrent;

#[cfg(not(feature = "torrent"))]
pub async fn download_torrent(
    _target: &str,
    _out_dir: &Path,
    _progress: Option<ProgressHandle>,
) -> anyhow::Result<crate::downloader::DownloadReport> {
    anyhow::bail!(
        "BitTorrent/magnet support is optional and not enabled in this build. Rebuild with: cargo build --release --features torrent"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_magnet_and_torrent_links() {
        assert!(is_magnet_or_torrent("magnet:?xt=urn:btih:0123456789abcdef&dn=Ubuntu+ISO"));
        assert!(is_magnet_or_torrent("https://example.com/distro.torrent?v=1"));
        assert!(!is_magnet_or_torrent("https://example.com/file.zip"));
        assert_eq!(
            guess_magnet_name("magnet:?xt=urn:btih:abc&dn=Linux%20ISO+2026&tr=udp://x"),
            "Linux ISO 2026"
        );
    }
}
