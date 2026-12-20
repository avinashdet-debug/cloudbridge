//! Lightweight OS disk-space inspection so large downloads fail cleanly before filling a drive.

use crate::manifest::format_bytes;
use anyhow::Result;
use std::path::Path;

/// Returns available free bytes on the volume hosting `dir`, if supported on this OS.
#[cfg(target_os = "windows")]
pub fn available_disk_bytes(dir: &Path) -> Option<u64> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let probe = if dir.exists() {
        dir
    } else {
        dir.parent().unwrap_or(dir)
    };
    let wide: Vec<u16> = OsStr::new(&probe.display().to_string())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_avail, &mut total, &mut total_free)
    };
    if ok != 0 {
        Some(free_avail)
    } else {
        None
    }
}

#[cfg(not(target_os = "windows"))]
pub fn available_disk_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// Ensures at least `required_bytes` (+ 32 MB safety cushion for temp/merge files) are free.
pub fn ensure_disk_space(dir: &Path, required_bytes: u64) -> Result<()> {
    if required_bytes == 0 {
        return Ok(());
    }
    const CUSHION: u64 = 32 * 1024 * 1024;
    if let Some(free) = available_disk_bytes(dir) {
        let needed = required_bytes.saturating_add(CUSHION);
        if free < needed {
            anyhow::bail!(
                "Insufficient disk space: {} required (+32 MB buffer), only {} free on target drive.",
                format_bytes(required_bytes),
                format_bytes(free)
            );
        }
    }
    Ok(())
}

/// Generates a non-colliding output filename (`file (1).ext`, `file (2).ext`, ...) when
/// a completed file already exists at `dir.join(file_name)`.
pub fn resolve_unique_filename(dir: &Path, file_name: &str) -> String {
    available_name(file_name, |name| {
        dir.join(name).exists() || dir.join(format!("{name}.part")).exists()
    })
}

pub fn available_name(file_name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(file_name) {
        return file_name.to_string();
    }
    let p = Path::new(file_name);
    let (stem, ext) = match (
        p.file_stem().and_then(|s| s.to_str()),
        p.extension().and_then(|s| s.to_str()),
    ) {
        (Some(st), Some(ex)) => (st.to_string(), format!(".{}", ex)),
        _ => (file_name.to_string(), String::new()),
    };
    for idx in 1..1000 {
        let next = format!("{} ({}){}", stem, idx, ext);
        if !taken(&next) {
            return next;
        }
    }
    format!(
        "{}_{}{}",
        stem,
        &uuid::Uuid::new_v4().simple().to_string()[..6],
        ext
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_filename_appends_counter_on_collision() {
        let base = std::env::temp_dir().join(format!("cb_sys_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&base).unwrap();
        assert_eq!(resolve_unique_filename(&base, "report.pdf"), "report.pdf");
        std::fs::write(base.join("report.pdf"), b"x").unwrap();
        assert_eq!(resolve_unique_filename(&base, "report.pdf"), "report (1).pdf");
        std::fs::write(base.join("report (1).pdf"), b"x").unwrap();
        assert_eq!(resolve_unique_filename(&base, "report.pdf"), "report (2).pdf");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_reports_nonzero_free_space() {
        let free = available_disk_bytes(&std::env::temp_dir());
        assert!(free.unwrap_or(0) > 0);
    }
}
