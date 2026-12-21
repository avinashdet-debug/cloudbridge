use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_download_dir")]
    pub download_dir: PathBuf,
    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_true")]
    pub auto_concurrency: bool,
    #[serde(default)]
    pub speed_limit_mbps: f64, // 0.0 = unlimited
    #[serde(default = "default_true")]
    pub auto_resume_online: bool,
    #[serde(default)]
    pub schedule_enabled: bool,
    #[serde(default = "default_max_active_downloads")]
    pub max_active_downloads: usize,
    #[serde(default)]
    pub category_folders: bool,
    #[serde(default = "default_true")]
    pub notify_sound: bool,
    #[serde(default)]
    pub auto_extract: bool,
    #[serde(default)]
    pub auto_qos: bool,
    #[serde(default = "default_true")]
    pub tail_hedging: bool,
    #[serde(default = "default_true")]
    pub auto_mirrors: bool,
    #[serde(default)]
    pub clipboard_watch: bool,
    #[serde(default)]
    pub auto_remux_mp4: bool,
    #[serde(default)]
    pub auto_scan_av: bool,
    #[serde(default)]
    pub av_scanner_path: String,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default = "default_on_conflict")]
    pub on_conflict: String, // "auto_rename" | "overwrite"
    #[serde(default = "default_on_complete")]
    pub on_complete_action: String, // "none" | "sleep" | "shutdown"
    #[serde(default)]
    pub remote_enabled: bool,
    #[serde(default)]
    pub remote_pin: String,
    #[serde(default = "default_schedule_start")]
    pub schedule_start: String, // "HH:MM" local time
    #[serde(default = "default_schedule_end")]
    pub schedule_end: String,   // "HH:MM" local time
    #[serde(default)]
    pub r2_public_url: String,
    #[serde(default)]
    pub oracle_peer_url: String,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_retry_backoff_secs")]
    pub retry_backoff_secs: u64,
    #[serde(default)]
    pub github: GitHubConfig,
    #[serde(default = "default_endpoints")]
    pub endpoints: Vec<CloudEndpoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GitHubConfig {
    #[serde(default)]
    pub repo: String,
    #[serde(default = "default_workflow")]
    pub workflow: String,
    #[serde(default = "default_ref")]
    pub ref_name: String,
    #[serde(default)]
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudEndpoint {
    pub name: String,
    pub url: String,
}

fn default_on_complete() -> String {
    "none".to_string()
}

fn default_on_conflict() -> String {
    "auto_rename".to_string()
}

fn default_max_active_downloads() -> usize {
    3
}

fn default_true() -> bool {
    true
}

fn default_schedule_start() -> String {
    "01:00".to_string()
}

fn default_schedule_end() -> String {
    "06:00".to_string()
}

fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .map(|d| d.join("CloudBridge Downloads"))
        .unwrap_or_else(|| PathBuf::from("downloads"))
}

fn default_cache_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join("CloudBridge").join("cache"))
        .unwrap_or_else(|| PathBuf::from("cache"))
}

fn default_concurrency() -> usize {
    16
}

fn default_max_retries() -> u32 {
    20
}

fn default_retry_backoff_secs() -> u64 {
    2
}

fn default_workflow() -> String {
    "cloud-fetch.yml".to_string()
}

fn default_ref() -> String {
    "main".to_string()
}

pub fn default_endpoints() -> Vec<CloudEndpoint> {
    vec![
        CloudEndpoint {
            name: "Google Global Edge".to_string(),
            url: "https://www.google.com/robots.txt".to_string(),
        },
        CloudEndpoint {
            name: "Cloudflare Anycast (2MB)".to_string(),
            url: "https://speed.cloudflare.com/__down?bytes=2097152".to_string(),
        },
        CloudEndpoint {
            name: "GitHub CDN".to_string(),
            url: "https://github.com/robots.txt".to_string(),
        },
        CloudEndpoint {
            name: "JsDelivr CDN".to_string(),
            url: "https://cdn.jsdelivr.net/npm/jquery@3.7.1/dist/jquery.min.js".to_string(),
        },
        CloudEndpoint {
            name: "Fastly Global".to_string(),
            url: "https://www.fastly.com/robots.txt".to_string(),
        },
    ]
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            cache_dir: default_cache_dir(),
            concurrency: default_concurrency(),
            auto_concurrency: true,
            speed_limit_mbps: 0.0,
            auto_resume_online: true,
            schedule_enabled: false,
            max_active_downloads: default_max_active_downloads(),
            category_folders: false,
            notify_sound: true,
            auto_extract: false,
            auto_qos: false,
            tail_hedging: true,
            auto_mirrors: true,
            clipboard_watch: false,
            auto_remux_mp4: false,
            auto_scan_av: false,
            av_scanner_path: String::new(),
            proxy_url: String::new(),
            on_conflict: default_on_conflict(),
            on_complete_action: default_on_complete(),
            remote_enabled: false,
            remote_pin: String::new(),
            schedule_start: default_schedule_start(),
            schedule_end: default_schedule_end(),
            r2_public_url: String::new(),
            oracle_peer_url: String::new(),
            max_retries: default_max_retries(),
            retry_backoff_secs: default_retry_backoff_secs(),
            github: GitHubConfig {
                repo: String::new(),
                workflow: default_workflow(),
                ref_name: default_ref(),
                token: String::new(),
            },
            endpoints: default_endpoints(),
        }
    }
}

impl AppConfig {
    pub fn default_config_path() -> PathBuf {
        let local = PathBuf::from("config.toml");
        if local.exists() {
            return local;
        }
        dirs::config_dir()
            .map(|d| d.join("CloudBridge").join("config.toml"))
            .unwrap_or(local)
    }

    pub fn jobs_state_path(&self) -> PathBuf {
        self.cache_dir
            .parent()
            .map(|p| p.join("jobs.json"))
            .unwrap_or_else(|| PathBuf::from("jobs.json"))
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let cfg_path = path
            .map(PathBuf::from)
            .unwrap_or_else(Self::default_config_path);
        if !cfg_path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&cfg_path)
            .with_context(|| format!("failed reading config at {}", cfg_path.display()))?;
        let mut cfg: Self = toml::from_str(&text)
            .with_context(|| format!("failed parsing config at {}", cfg_path.display()))?;
        cfg.concurrency = cfg.concurrency.clamp(1, 32);
        cfg.max_active_downloads = cfg.max_active_downloads.clamp(1, 16);
        if cfg.speed_limit_mbps < 0.0 || !cfg.speed_limit_mbps.is_finite() {
            cfg.speed_limit_mbps = 0.0;
        }
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let text = toml::to_string_pretty(self)?;
        crate::manifest::write_atomic(path, text.as_bytes())
            .with_context(|| format!("failed writing config to {}", path.display()))?;
        Ok(())
    }

    pub fn github_token(&self) -> Option<String> {
        if let Ok(tok) = std::env::var("GITHUB_TOKEN") {
            if !tok.trim().is_empty() {
                return Some(tok.trim().to_string());
            }
        }
        if !self.github.token.trim().is_empty() {
            return Some(self.github.token.trim().to_string());
        }
        None
    }

    /// Returns true if current local wall-clock time falls inside `[schedule_start, schedule_end)`.
    /// Supports overnight windows like `"23:00"` -> `"06:00"`.
    pub fn within_schedule_now(&self) -> bool {
        if !self.schedule_enabled {
            return true;
        }
        let now = chrono::Local::now();
        let now_mins = (now.format("%H").to_string().parse::<u32>().unwrap_or(0) * 60)
            + now.format("%M").to_string().parse::<u32>().unwrap_or(0);
        let parse_hhmm = |s: &str| -> Option<u32> {
            let mut parts = s.trim().split(':');
            let h = parts.next()?.parse::<u32>().ok()?;
            let m = parts.next()?.parse::<u32>().ok()?;
            if h < 24 && m < 60 {
                Some(h * 60 + m)
            } else {
                None
            }
        };
        let (Some(start), Some(end)) = (
            parse_hhmm(&self.schedule_start),
            parse_hhmm(&self.schedule_end),
        ) else {
            return true;
        };
        if start == end {
            true
        } else if start < end {
            now_mins >= start && now_mins < end
        } else {
            // Overnight window e.g. 23:00 -> 06:00
            now_mins >= start || now_mins < end
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_disabled_and_equal_always_allow() {
        let mut cfg = AppConfig {
            schedule_enabled: false,
            ..AppConfig::default()
        };
        assert!(cfg.within_schedule_now());
        cfg.schedule_enabled = true;
        cfg.schedule_start = "04:00".to_string();
        cfg.schedule_end = "04:00".to_string();
        assert!(cfg.within_schedule_now());
        cfg.schedule_start = "invalid".to_string();
        assert!(cfg.within_schedule_now());
    }
}
