//! Lightweight, pure-Rust async FTP client (`ftp://`) supporting:
//! - Anonymous or `user:pass@` login
//! - `TYPE I` binary transfer + `SIZE` query
//! - `EPSV` (IPv4/IPv6) with automatic `PASV` fallback
//! - Exact-byte `REST <offset>` resume on `.part` files
//! - Global & per-file `SpeedLimiter`, pause/cancel signals, retries, and SHA-256 verification

use crate::downloader::{
    DownloadReport, ProgressHandle, SegmentSnapshot, SpeedLimiter, CANCELLED_SENTINEL,
    PAUSED_SENTINEL,
};
use crate::manifest::{percent_decode, sanitize_filename, sha256_file};
use anyhow::{Context, Result};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use url::Url;

pub fn is_ftp_url(url: &str) -> bool {
    url.trim().to_ascii_lowercase().starts_with("ftp://")
}

/// Strips embedded `user:pass@` credentials from an FTP URL before saving/displaying.
pub fn redact_url_credentials(raw: &str) -> String {
    let Ok(mut u) = Url::parse(raw) else {
        return raw.to_string();
    };
    if !u.username().is_empty() || u.password().is_some() {
        let _ = u.set_username("");
        let _ = u.set_password(None);
        u.to_string()
    } else {
        raw.to_string()
    }
}

async fn read_ftp_reply(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Result<(u16, String)> {
    let mut first_line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut first_line))
        .await
        .context("FTP control read timed out")??;
    if n == 0 {
        anyhow::bail!("FTP server closed control connection");
    }
    let line = first_line.trim_end_matches(&['\r', '\n'][..]).to_string();
    if line.len() < 3 {
        anyhow::bail!("Malformed FTP reply: {}", line);
    }
    let code: u16 = line[..3].parse().context("Invalid FTP reply code")?;
    let mut full = line.clone();
    // Multiline reply starts with "NNN-" and ends with "NNN ".
    if line.as_bytes().get(3) == Some(&b'-') {
        let end_prefix = format!("{:03} ", code);
        loop {
            let mut more = String::new();
            let m = tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut more))
                .await
                .context("FTP multiline read timed out")??;
            if m == 0 {
                break;
            }
            let ml = more.trim_end_matches(&['\r', '\n'][..]);
            full.push('\n');
            full.push_str(ml);
            if ml.starts_with(&end_prefix) {
                break;
            }
        }
    }
    Ok((code, full))
}

async fn send_ftp_cmd(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    cmd: &str,
) -> Result<(u16, String)> {
    writer
        .write_all(format!("{}\r\n", cmd).as_bytes())
        .await
        .with_context(|| format!("FTP write failed for {}", cmd.split(' ').next().unwrap_or(cmd)))?;
    writer.flush().await?;
    read_ftp_reply(reader).await
}

fn parse_epsv_port(reply: &str) -> Option<u16> {
    // Format: 229 Entering Extended Passive Mode (|||port|)
    let start = reply.find('(')?;
    let end = reply[start..].find(')')?;
    let inside = &reply[start + 1..start + end];
    let mut parts = inside.split('|');
    let _ = parts.next()?;
    let _ = parts.next()?;
    let _ = parts.next()?;
    let port_s = parts.next()?.trim();
    port_s.parse::<u16>().ok()
}

fn parse_pasv_addr(reply: &str) -> Option<(String, u16)> {
    // Format: 227 Entering Passive Mode (h1,h2,h3,h4,p1,p2)
    let start = reply.find('(')?;
    let end = reply[start..].find(')')?;
    let nums: Vec<u16> = reply[start + 1..start + end]
        .split(',')
        .filter_map(|s| s.trim().parse::<u16>().ok())
        .collect();
    if nums.len() != 6 {
        return None;
    }
    let ip = format!("{}.{}.{}.{}", nums[0], nums[1], nums[2], nums[3]);
    let port = nums[4] * 256 + nums[5];
    Some((ip, port))
}

#[allow(clippy::too_many_arguments)]
pub async fn download_ftp(
    ftp_url: &str,
    out_dir: &Path,
    output_name: Option<&str>,
    max_retries: u32,
    retry_backoff_secs: u64,
    expected_sha256: Option<&str>,
    global_limiter: Option<Arc<SpeedLimiter>>,
    job_limiter: Option<Arc<SpeedLimiter>>,
    progress: Option<ProgressHandle>,
) -> Result<DownloadReport> {
    let parsed = Url::parse(ftp_url).context("invalid FTP URL")?;
    if parsed.scheme() != "ftp" {
        anyhow::bail!("unsupported scheme for FTP engine: {}", parsed.scheme());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("FTP URL missing host"))?
        .to_string();
    let ctrl_port = parsed.port().unwrap_or(21);
    let user = if parsed.username().is_empty() {
        "anonymous".to_string()
    } else {
        percent_decode(parsed.username())
    };
    let pass = parsed
        .password()
        .map(percent_decode)
        .unwrap_or_else(|| "cloudbridge@example.com".to_string());
    let remote_path = percent_decode(parsed.path());
    if remote_path.is_empty() || remote_path == "/" {
        anyhow::bail!("FTP URL must point to a file path");
    }

    let guessed = remote_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download.bin");
    let file_name = output_name
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_filename)
        .unwrap_or_else(|| sanitize_filename(guessed));

    std::fs::create_dir_all(out_dir)?;
    let final_path = out_dir.join(&file_name);
    let part_path = out_dir.join(format!("{}.part", file_name));
    let started = Instant::now();

    let mut existing_len = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let mut downloaded_now = 0u64;
    let mut total_size: u64 = 0;

    if let Some(ref p) = progress {
        if let Ok(mut n) = p.file_name.write() {
            *n = file_name.clone();
        }
        if let Ok(mut sp) = p.save_path.write() {
            *sp = final_path.display().to_string();
        }
        p.resumable.store(true, Ordering::Relaxed);
        p.chunks_total.store(1, Ordering::Relaxed);
        p.chunks_done.store(0, Ordering::Relaxed);
        p.done_bytes.store(existing_len, Ordering::Relaxed);
        p.set_tuning_note("FTP binary stream (resumable)");
    }

    let mut attempt = 0u32;
    loop {
        if let Some(ref p) = progress {
            if p.is_cancelled() {
                let _ = std::fs::remove_file(&part_path);
                anyhow::bail!("{}", CANCELLED_SENTINEL);
            }
            if p.is_paused() {
                anyhow::bail!("{}", PAUSED_SENTINEL);
            }
        }

        let res: Result<()> = async {
            let ctrl = tokio::time::timeout(
                Duration::from_secs(12),
                TcpStream::connect((host.as_str(), ctrl_port)),
            )
            .await
            .context("FTP connect timed out")??;
            let (rh, mut wh) = ctrl.into_split();
            let mut reader = BufReader::new(rh);

            let (code, msg) = read_ftp_reply(&mut reader).await?;
            if code >= 400 {
                anyhow::bail!("FTP greeting error {}: {}", code, msg);
            }

            let (ucode, umsg) = send_ftp_cmd(&mut wh, &mut reader, &format!("USER {}", user)).await?;
            if ucode == 331 {
                let (pcode, pmsg) =
                    send_ftp_cmd(&mut wh, &mut reader, &format!("PASS {}", pass)).await?;
                if pcode >= 400 {
                    anyhow::bail!("FTP login failed {}: {}", pcode, pmsg);
                }
            } else if ucode >= 400 {
                anyhow::bail!("FTP USER rejected {}: {}", ucode, umsg);
            }

            let _ = send_ftp_cmd(&mut wh, &mut reader, "TYPE I").await?;

            if let Ok((scode, smsg)) =
                send_ftp_cmd(&mut wh, &mut reader, &format!("SIZE {}", remote_path)).await
            {
                if scode == 213 {
                    if let Ok(sz) = smsg[3..].trim().parse::<u64>() {
                        total_size = sz;
                        crate::sysinfo::ensure_disk_space(out_dir, sz.saturating_sub(existing_len))?;
                        if let Some(ref p) = progress {
                            p.total_bytes.store(sz, Ordering::Relaxed);
                        }
                    }
                }
            }

            // Open passive data channel via EPSV, falling back to PASV.
            let (data_host, data_port) = match send_ftp_cmd(&mut wh, &mut reader, "EPSV").await {
                Ok((229, rep)) => {
                    let port = parse_epsv_port(&rep)
                        .ok_or_else(|| anyhow::anyhow!("Invalid EPSV reply: {}", rep))?;
                    (host.clone(), port)
                }
                _ => {
                    let (pcode, prep) = send_ftp_cmd(&mut wh, &mut reader, "PASV").await?;
                    if pcode != 227 {
                        anyhow::bail!("FTP PASV failed {}: {}", pcode, prep);
                    }
                    parse_pasv_addr(&prep)
                        .ok_or_else(|| anyhow::anyhow!("Invalid PASV reply: {}", prep))?
                }
            };

            let mut data_stream = tokio::time::timeout(
                Duration::from_secs(12),
                TcpStream::connect((data_host.as_str(), data_port)),
            )
            .await
            .context("FTP data connect timed out")??;

            let mut append = false;
            if existing_len > 0 {
                if let Ok((rcode, _)) =
                    send_ftp_cmd(&mut wh, &mut reader, &format!("REST {}", existing_len)).await
                {
                    if rcode == 350 {
                        append = true;
                    } else {
                        existing_len = 0;
                    }
                } else {
                    existing_len = 0;
                }
            }

            let (retr_code, retr_msg) =
                send_ftp_cmd(&mut wh, &mut reader, &format!("RETR {}", remote_path)).await?;
            if retr_code != 150 && retr_code != 125 {
                anyhow::bail!("FTP RETR failed {}: {}", retr_code, retr_msg);
            }

            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(&part_path)?;

            if let Some(ref p) = progress {
                if let Ok(mut segs) = p.segments.write() {
                    *segs = vec![SegmentSnapshot {
                        id: 0,
                        start: 0,
                        end: total_size.saturating_sub(1),
                        done: existing_len,
                        total: total_size,
                        status: "active".to_string(),
                        retries: attempt,
                        speed_mbps: 0.0,
                    }];
                }
            }

            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if let Some(ref p) = progress {
                    if p.is_cancelled() {
                        drop(file);
                        let _ = std::fs::remove_file(&part_path);
                        anyhow::bail!("{}", CANCELLED_SENTINEL);
                    }
                    if p.is_paused() {
                        let _ = file.flush();
                        p.set_segment_status(0, "paused", Some(existing_len), Some(attempt));
                        anyhow::bail!("{}", PAUSED_SENTINEL);
                    }
                }
                let n = tokio::time::timeout(Duration::from_secs(20), data_stream.read(&mut buf))
                    .await
                    .context("FTP data read timed out")??;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n])?;
                let nb = n as u64;
                existing_len += nb;
                downloaded_now += nb;
                if let Some(ref lim) = global_limiter {
                    if !lim.throttle(nb, progress.as_ref()).await {
                        let _ = file.flush();
                        if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                            drop(file);
                            let _ = std::fs::remove_file(&part_path);
                            anyhow::bail!("{}", CANCELLED_SENTINEL);
                        }
                        anyhow::bail!("{}", PAUSED_SENTINEL);
                    }
                }
                if let Some(ref lim) = job_limiter {
                    if !lim.throttle(nb, progress.as_ref()).await {
                        let _ = file.flush();
                        if progress.as_ref().map(|p| p.is_cancelled()).unwrap_or(false) {
                            drop(file);
                            let _ = std::fs::remove_file(&part_path);
                            anyhow::bail!("{}", CANCELLED_SENTINEL);
                        }
                        anyhow::bail!("{}", PAUSED_SENTINEL);
                    }
                }
                if let Some(ref p) = progress {
                    p.done_bytes.fetch_add(nb, Ordering::Relaxed);
                    if total_size == 0 {
                        p.total_bytes.store(existing_len, Ordering::Relaxed);
                    }
                    p.set_segment_status(0, "active", Some(existing_len), Some(attempt));
                }
            }
            file.flush()?;
            drop(data_stream);
            if total_size > 0 && existing_len < total_size {
                anyhow::bail!("FTP unexpected EOF ({}/{})", existing_len, total_size);
            }
            let _ = read_ftp_reply(&mut reader).await;
            let _ = send_ftp_cmd(&mut wh, &mut reader, "QUIT").await;
            Ok(())
        }
        .await;

        match res {
            Ok(()) => break,
            Err(e) => {
                let s = e.to_string();
                if s.contains(CANCELLED_SENTINEL) || s.contains(PAUSED_SENTINEL) {
                    return Err(e);
                }
                attempt += 1;
                if attempt > max_retries {
                    return Err(e);
                }
                let wait = Duration::from_secs((retry_backoff_secs.max(1) * attempt.min(5) as u64).min(12));
                tokio::time::sleep(wait).await;
            }
        }
    }

    if let Some(ref p) = progress {
        p.chunks_done.store(1, Ordering::Relaxed);
        p.total_bytes.store(existing_len, Ordering::Relaxed);
        p.set_segment_status(0, "done", Some(existing_len), Some(attempt));
    }
    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&part_path, &final_path)?;

    let (sha256, hash_status) = match expected_sha256
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| crate::manifest::is_valid_sha256(s))
    {
        Some(exp) => match sha256_file(&final_path) {
            Ok((actual, _)) if actual.eq_ignore_ascii_case(&exp) => (Some(actual), "verified".to_string()),
            Ok((actual, _)) => (Some(actual), "mismatch".to_string()),
            Err(_) => (None, "skipped".to_string()),
        },
        None if existing_len <= 128 * 1024 * 1024 => match sha256_file(&final_path) {
            Ok((actual, _)) => (Some(actual), "computed".to_string()),
            Err(_) => (None, "skipped".to_string()),
        },
        None => (None, "skipped".to_string()),
    };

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
        etag: None,
        tuning_note: "FTP binary stream".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn redacts_ftp_credentials_and_parses_epsv_pasv() {
        assert_eq!(
            redact_url_credentials("ftp://alice:secret@example.com/pub/a.zip"),
            "ftp://example.com/pub/a.zip"
        );
        assert_eq!(parse_epsv_port("229 Entering Extended Passive Mode (|||43210|)"), Some(43210));
        assert_eq!(
            parse_pasv_addr("227 Entering Passive Mode (127,0,0,1,10,2)"),
            Some(("127.0.0.1".to_string(), 2562))
        );
    }

    #[tokio::test]
    async fn ftp_download_and_rest_resume_against_mock_server() {
        let payload = Arc::new(b"CLOUDBRIDGE_FTP_RESUME_TEST_PAYLOAD_0123456789".to_vec());
        let expected_sha = crate::manifest::sha256_bytes(&payload);
        let ctrl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctrl_port = ctrl_listener.local_addr().unwrap().port();
        let srv_payload = payload.clone();

        let srv = tokio::spawn(async move {
            let (sock, _) = ctrl_listener.accept().await.unwrap();
            let (rh, mut wh) = sock.into_split();
            let mut r = BufReader::new(rh);
            wh.write_all(b"220 MockFTP ready\r\n").await.unwrap();
            let mut data_listener: Option<TcpListener> = None;
            let mut offset = 0usize;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let cmd = line.trim();
                if cmd.starts_with("USER ") {
                    wh.write_all(b"331 Password required\r\n").await.unwrap();
                } else if cmd.starts_with("PASS ") {
                    wh.write_all(b"230 Logged in\r\n").await.unwrap();
                } else if cmd == "TYPE I" {
                    wh.write_all(b"200 Binary mode\r\n").await.unwrap();
                } else if cmd.starts_with("SIZE ") {
                    wh.write_all(format!("213 {}\r\n", srv_payload.len()).as_bytes())
                        .await
                        .unwrap();
                } else if cmd == "EPSV" {
                    let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let p = dl.local_addr().unwrap().port();
                    data_listener = Some(dl);
                    wh.write_all(format!("229 Entering Extended Passive Mode (|||{}|)\r\n", p).as_bytes())
                        .await
                        .unwrap();
                } else if let Some(rest_s) = cmd.strip_prefix("REST ") {
                    offset = rest_s.trim().parse().unwrap_or(0);
                    wh.write_all(b"350 Restart position accepted\r\n").await.unwrap();
                } else if cmd.starts_with("RETR ") {
                    wh.write_all(b"150 Opening data connection\r\n").await.unwrap();
                    let dl = data_listener.take().unwrap();
                    let (mut ds, _) = dl.accept().await.unwrap();
                    ds.write_all(&srv_payload[offset..]).await.unwrap();
                    drop(ds);
                    wh.write_all(b"226 Transfer complete\r\n").await.unwrap();
                } else if cmd == "QUIT" {
                    wh.write_all(b"221 Bye\r\n").await.unwrap();
                    break;
                }
            }
        });

        let out_dir = std::env::temp_dir().join(format!("cb_ftp_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&out_dir).unwrap();
        // Pre-write first 12 bytes to verify exact-byte REST resume!
        std::fs::write(out_dir.join("test.bin.part"), &payload[..12]).unwrap();

        let rep = download_ftp(
            &format!("ftp://127.0.0.1:{}/test.bin", ctrl_port),
            &out_dir,
            Some("test.bin"),
            0,
            1,
            Some(&expected_sha),
            None,
            None,
            None,
        )
        .await
        .unwrap();

        assert_eq!(rep.hash_status, "verified");
        assert_eq!(rep.downloaded_bytes, (payload.len() - 12) as u64);
        assert_eq!(std::fs::read(&rep.output_path).unwrap(), *payload);

        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
