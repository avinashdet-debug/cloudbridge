//! Optional FFmpeg post-processing (remux TS->MP4, mux DASH video+audio, extract MP3/M4A)
//! and opt-in antivirus scanning (Windows Defender `MpCmdRun.exe` or custom scanner binary).

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Detects an available `ffmpeg` executable on PATH or common Windows install locations.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let probe = if cfg!(target_os = "windows") {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    if Command::new(probe)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return Some(PathBuf::from(probe));
    }
    #[cfg(target_os = "windows")]
    {
        let candidates = [
            r"C:\ffmpeg\bin\ffmpeg.exe",
            r"C:\Program Files\ffmpeg\bin\ffmpeg.exe",
            r"C:\ProgramData\chocolatey\bin\ffmpeg.exe",
        ];
        for c in candidates {
            let p = PathBuf::from(c);
            if p.is_file() {
                return Some(p);
            }
        }
        if let Some(local) = dirs::data_local_dir() {
            let pkg_root = local.join("Microsoft").join("WinGet").join("Packages");
            if let Ok(entries) = std::fs::read_dir(pkg_root) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.contains("ffmpeg") {
                        let p = find_file_named(&e.path(), "ffmpeg.exe", 4);
                        if p.is_some() {
                            return p;
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn find_file_named(dir: &Path, target: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case(target))
                .unwrap_or(false)
        {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(found) = find_file_named(&p, target, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

/// Detects Windows Defender CLI (`MpCmdRun.exe`) if available.
pub fn find_defender() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let p = PathBuf::from(r"C:\Program Files\Windows Defender\MpCmdRun.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Losslessly remuxes an MPEG-TS (`.ts`) or container file to seekable faststart `.mp4`.
pub fn remux_to_mp4(input: &Path) -> Result<PathBuf> {
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        anyhow::anyhow!("FFmpeg is not installed. Install FFmpeg to enable MP4 remuxing.")
    })?;
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let out_name = crate::sysinfo::resolve_unique_filename(parent, &format!("{}.mp4", stem));
    let out = parent.join(out_name);
    let status = Command::new(ffmpeg)
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&out)
        .status()
        .context("failed running ffmpeg remux")?;
    if !status.success() {
        let _ = std::fs::remove_file(&out);
        anyhow::bail!("ffmpeg remux failed with exit status {}", status);
    }
    Ok(out)
}

/// Losslessly muxes separate video and audio tracks (e.g., from DASH `.mpd`) into one `.mp4`.
pub fn mux_video_audio(video: &Path, audio: &Path, output: &Path) -> Result<()> {
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        anyhow::anyhow!("FFmpeg is not installed. Saved separate video and audio files.")
    })?;
    let status = Command::new(ffmpeg)
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(video)
        .arg("-i")
        .arg(audio)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output)
        .status()
        .context("failed running ffmpeg mux")?;
    if !status.success() {
        let _ = std::fs::remove_file(output);
        anyhow::bail!("ffmpeg mux failed with exit status {}", status);
    }
    Ok(())
}

/// Extracts/converts media audio or remuxes container to `mp4`, `mp3`, or `m4a`.
pub fn convert_media(input: &Path, format: &str) -> Result<PathBuf> {
    let fmt = format.trim().to_ascii_lowercase();
    if fmt == "mp4" {
        return remux_to_mp4(input);
    }
    if fmt != "mp3" && fmt != "m4a" {
        anyhow::bail!("Unsupported conversion format: {} (use mp4, mp3, or m4a)", format);
    }
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        anyhow::anyhow!("FFmpeg is not installed. Install FFmpeg to convert or extract audio.")
    })?;
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("audio");
    let out_name = crate::sysinfo::resolve_unique_filename(parent, &format!("{}.{}", stem, fmt));
    let out = parent.join(out_name);

    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-y", "-loglevel", "error", "-i"])
        .arg(input)
        .arg("-vn");
    if fmt == "mp3" {
        cmd.args(["-codec:a", "libmp3lame", "-q:a", "2"]);
    } else {
        cmd.args(["-codec:a", "aac", "-b:a", "192k"]);
    }
    let status = cmd.arg(&out).status().context("failed running ffmpeg convert")?;
    if !status.success() {
        let _ = std::fs::remove_file(&out);
        anyhow::bail!("ffmpeg conversion failed with exit status {}", status);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanOutcome {
    Clean,
    ThreatFound,
    Skipped(String),
}

/// Runs an antivirus scan using Windows Defender (`MpCmdRun.exe`) or an optional custom command.
pub fn scan_file(path: &Path, custom_scanner: &str) -> ScanOutcome {
    if !path.is_file() {
        return ScanOutcome::Skipped("file missing".to_string());
    }
    let custom = custom_scanner.trim();
    if !custom.is_empty() {
        let status = Command::new(custom).arg(path).status();
        return match status {
            Ok(s) if s.success() => ScanOutcome::Clean,
            Ok(s) if s.code() == Some(2) => ScanOutcome::ThreatFound,
            Ok(s) => ScanOutcome::Skipped(format!("scanner exited {}", s)),
            Err(e) => ScanOutcome::Skipped(e.to_string()),
        };
    }
    if let Some(defender) = find_defender() {
        let status = Command::new(defender)
            .args(["-Scan", "-ScanType", "3", "-File"])
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        return match status {
            Ok(s) if s.success() => ScanOutcome::Clean,
            Ok(s) if s.code() == Some(2) => ScanOutcome::ThreatFound,
            Ok(s) => ScanOutcome::Skipped(format!("Defender exited {}", s)),
            Err(e) => ScanOutcome::Skipped(e.to_string()),
        };
    }
    ScanOutcome::Skipped("no AV scanner found".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_conversion_format() {
        let err = convert_media(Path::new("video.mp4"), "avi").unwrap_err();
        assert!(err.to_string().contains("Unsupported conversion format"));
    }

    #[test]
    fn scan_missing_file_returns_skipped() {
        let res = scan_file(Path::new("Z:\\definitely_does_not_exist_12345.bin"), "");
        assert!(matches!(res, ScanOutcome::Skipped(_)));
    }
}
