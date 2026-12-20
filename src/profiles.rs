//! Domain Speed Memory (`host_profiles.json`).
//! Remembers each hostname's proven optimal concurrency and throughput (strictly
//! hostnames + tuning numbers — zero URLs, filenames, or cookies stored).

use crate::manifest::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostProfile {
    pub best_threads: usize,
    pub avg_mbps: f64,
    pub samples: u32,
    pub last_updated: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HostProfileStore {
    #[serde(default)]
    pub hosts: HashMap<String, HostProfile>,
}

pub fn host_key_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

impl HostProfileStore {
    pub fn load(path: &Path) -> Self {
        if !path.is_file() {
            return Self::default();
        }
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = write_atomic(path, json.as_bytes());
        }
    }

    pub fn suggested_threads(&self, url: &str, max_cap: usize) -> Option<usize> {
        let host = host_key_from_url(url)?;
        let prof = self.hosts.get(&host)?;
        if prof.samples == 0 || prof.best_threads == 0 {
            return None;
        }
        Some(prof.best_threads.clamp(1, max_cap.max(1)))
    }

    pub fn record_sample(&mut self, url: &str, threads: usize, mbps: f64) {
        if !mbps.is_finite() || mbps <= 0.05 {
            return;
        }
        let Some(host) = host_key_from_url(url) else {
            return;
        };
        let thr = threads.clamp(1, 32);
        let now = chrono::Utc::now().to_rfc3339();
        match self.hosts.get_mut(&host) {
            Some(p) => {
                // Keep thread count that delivered >= 95% of best measured speed, or update on improvement.
                if mbps >= p.avg_mbps * 1.05 {
                    p.best_threads = thr;
                }
                p.avg_mbps = p.avg_mbps * 0.6 + mbps * 0.4;
                p.samples = p.samples.saturating_add(1);
                p.last_updated = now;
            }
            None => {
                // Cap stored hosts at 250 to keep file tiny forever.
                if self.hosts.len() >= 250 {
                    if let Some(oldest) = self
                        .hosts
                        .iter()
                        .min_by_key(|(_, v)| &v.last_updated)
                        .map(|(k, _)| k.clone())
                    {
                        self.hosts.remove(&oldest);
                    }
                }
                self.hosts.insert(
                    host,
                    HostProfile {
                        best_threads: thr,
                        avg_mbps: mbps,
                        samples: 1,
                        last_updated: now,
                    },
                );
            }
        }
    }

    pub fn default_path(cache_dir: &Path) -> PathBuf {
        cache_dir
            .parent()
            .map(|p| p.join("host_profiles.json"))
            .unwrap_or_else(|| PathBuf::from("host_profiles.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_fastest_threads_and_persists_cleanly() {
        let base = std::env::temp_dir().join(format!("cb_prof_test_{}", uuid::Uuid::new_v4().simple()));
        let path = base.join("host_profiles.json");
        let mut store = HostProfileStore::default();
        store.record_sample("https://cdn.example.com/file1.bin?token=secret", 8, 40.0);
        store.record_sample("https://cdn.example.com/file2.bin", 16, 85.0);
        store.record_sample("https://cdn.example.com/file3.bin", 4, 25.0);
        assert_eq!(store.suggested_threads("https://cdn.example.com/new.iso", 32), Some(16));
        assert_eq!(store.suggested_threads("https://cdn.example.com/new.iso", 12), Some(12));
        store.save(&path);

        // Must NOT leak query tokens or full URLs into JSON file.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("secret"));
        assert!(!raw.contains("file1.bin"));
        let loaded = HostProfileStore::load(&path);
        assert_eq!(loaded.suggested_threads("https://cdn.example.com/x.zip", 32), Some(16));
        let _ = std::fs::remove_dir_all(&base);
    }
}
