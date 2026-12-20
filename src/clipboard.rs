//! Opt-in Clipboard Download URL Watcher (Windows Win32).
//! Uses `GetClipboardSequenceNumber()` so idle polling costs virtually zero CPU
//! and only opens the clipboard when the user actually copies something new.

pub fn looks_like_download_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 2048 || s.contains(['\n', '\r', ' ', '\t']) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("https://localhost")
    {
        return None;
    }
    if lower.starts_with("magnet:?") {
        return if crate::torrent::torrent_engine_enabled() {
            Some(s.to_string())
        } else {
            None
        };
    }
    if lower.starts_with("ftp://") {
        return Some(s.to_string());
    }
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let no_q = lower.split(['?', '#']).next().unwrap_or(&lower);
    let last = no_q.rsplit('/').next().unwrap_or("");
    let ext = last
        .rsplit('.')
        .next()
        .filter(|_| last.contains('.'))
        .unwrap_or("");
    const DL_EXTS: &[&str] = &[
        "zip", "rar", "7z", "tar", "gz", "tgz", "xz", "bz2", "zst", "iso", "img", "dmg", "exe",
        "msi", "msix", "deb", "rpm", "apk", "appimage", "mp4", "mkv", "webm", "mov", "avi",
        "mp3", "flac", "m4a", "wav", "ogg", "opus", "pdf", "epub", "m3u8", "mpd", "torrent",
        "meta4", "metalink", "bin",
    ];
    if !DL_EXTS.contains(&ext) {
        return None;
    }
    if (ext == "m3u8" || ext == "mpd") && crate::hls::is_restricted_host(s) {
        return None;
    }
    Some(s.to_string())
}

#[cfg(target_os = "windows")]
pub fn sequence_number() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(target_os = "windows"))]
pub fn sequence_number() -> u32 {
    0
}

#[cfg(target_os = "windows")]
pub fn read_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut result = None;
        let handle = GetClipboardData(CF_UNICODETEXT);
        if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while len < 4096 && *ptr.add(len) != 0 {
                    len += 1;
                }
                if len > 0 && len < 4096 {
                    let slice = std::slice::from_raw_parts(ptr, len);
                    result = Some(String::from_utf16_lossy(slice));
                }
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        result
    }
}

#[cfg(not(target_os = "windows"))]
pub fn read_text() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_download_urls_and_ignores_regular_pages() {
        assert!(looks_like_download_url("https://example.com/archive.zip?token=abc").is_some());
        assert!(looks_like_download_url("ftp://ftp.example.com/readme.txt").is_some());
        assert!(looks_like_download_url("https://example.com/article").is_none());
        assert!(looks_like_download_url("http://127.0.0.1:8787/file.zip").is_none());
        assert!(looks_like_download_url("hello world\nhttps://example.com/a.zip").is_none());
        assert!(looks_like_download_url("https://youtube.com/stream.m3u8").is_none());
    }
}
