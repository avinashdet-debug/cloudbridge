use crate::config::{AppConfig, CloudEndpoint};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchResult {
    pub name: String,
    pub url: String,
    pub ok: bool,
    pub ttfb_ms: Option<u64>,
    pub throughput_mbps: Option<f64>,
    pub bytes_read: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudJobRequest {
    pub source_url: String,
    pub output_name: Option<String>,
    pub chunk_size_mb: u32,
    pub zstd_level: i32,
    pub extract_subpath: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudReleaseInfo {
    pub tag_name: String,
    pub name: String,
    pub created_at: String,
    pub html_url: String,
    pub manifest_url: Option<String>,
    pub asset_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudRunInfo {
    pub id: u64,
    pub status: String,
    pub conclusion: Option<String>,
    pub html_url: String,
    pub created_at: String,
    pub display_title: String,
}

/// Benchmarks configured cloud/CDN/LAN endpoints by measuring TTFB latency and
/// actual streamed throughput over the current Wi-Fi/local link.
pub async fn bench_endpoints(client: &Client, endpoints: &[CloudEndpoint]) -> Vec<BenchResult> {
    let mut results = Vec::with_capacity(endpoints.len());
    for ep in endpoints {
        let start = Instant::now();
        let req = client.get(&ep.url).timeout(Duration::from_secs(12)).send().await;
        match req {
            Ok(resp) if resp.status().is_success() => {
                let ttfb_ms = start.elapsed().as_millis() as u64;
                let mut stream = resp.bytes_stream();
                let dl_start = Instant::now();
                let mut bytes_read = 0u64;
                let cap = 2 * 1024 * 1024u64; // sample up to 2 MB so bench stays snappy
                while let Some(Ok(chunk)) = stream.next().await {
                    bytes_read += chunk.len() as u64;
                    if bytes_read >= cap || dl_start.elapsed() > Duration::from_secs(5) {
                        break;
                    }
                }
                let dl_secs = dl_start.elapsed().as_secs_f64().max(0.001);
                let mbps = (bytes_read as f64 * 8.0) / (dl_secs * 1_000_000.0);
                results.push(BenchResult {
                    name: ep.name.clone(),
                    url: ep.url.clone(),
                    ok: true,
                    ttfb_ms: Some(ttfb_ms),
                    throughput_mbps: Some(mbps),
                    bytes_read,
                    error: None,
                });
            }
            Ok(resp) => results.push(BenchResult {
                name: ep.name.clone(),
                url: ep.url.clone(),
                ok: false,
                ttfb_ms: Some(start.elapsed().as_millis() as u64),
                throughput_mbps: None,
                bytes_read: 0,
                error: Some(format!("HTTP {}", resp.status())),
            }),
            Err(e) => results.push(BenchResult {
                name: ep.name.clone(),
                url: ep.url.clone(),
                ok: false,
                ttfb_ms: None,
                throughput_mbps: None,
                bytes_read: 0,
                error: Some(e.to_string()),
            }),
        }
    }

    // Sort reachable endpoints fastest-first (highest throughput, then lowest TTFB).
    results.sort_by(|a, b| match (a.ok, b.ok) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (true, true) => {
            let ta = a.throughput_mbps.unwrap_or(0.0);
            let tb = b.throughput_mbps.unwrap_or(0.0);
            tb.partial_cmp(&ta)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.ttfb_ms.unwrap_or(u64::MAX).cmp(&b.ttfb_ms.unwrap_or(u64::MAX)))
        }
        (false, false) => std::cmp::Ordering::Equal,
    });
    results
}

/// Dispatches the free GitHub Actions `cloud-fetch.yml` workflow so a fast cloud runner
/// downloads, filters, zstd-compresses, chunks, and publishes a release manifest while
/// your PC can go offline.
pub async fn submit_github_job(
    client: &Client,
    cfg: &AppConfig,
    job: &CloudJobRequest,
) -> Result<String> {
    if cfg.github.repo.trim().is_empty() {
        anyhow::bail!(
            "github.repo is not set. Configure e.g. \"username/cloudbridge\" in config.toml"
        );
    }
    let token = cfg.github_token().ok_or_else(|| {
        anyhow::anyhow!("GITHUB_TOKEN env var (or github.token in config.toml) is required")
    })?;

    let api_url = format!(
        "https://api.github.com/repos/{}/actions/workflows/{}/dispatches",
        cfg.github.repo.trim(),
        cfg.github.workflow.trim()
    );

    let mut inputs = serde_json::Map::new();
    inputs.insert(
        "source_url".to_string(),
        serde_json::Value::String(job.source_url.clone()),
    );
    inputs.insert(
        "output_name".to_string(),
        serde_json::Value::String(job.output_name.clone().unwrap_or_default()),
    );
    inputs.insert(
        "chunk_size_mb".to_string(),
        serde_json::Value::String(job.chunk_size_mb.max(1).to_string()),
    );
    inputs.insert(
        "zstd_level".to_string(),
        serde_json::Value::String(job.zstd_level.clamp(1, 19).to_string()),
    );
    inputs.insert(
        "extract_subpath".to_string(),
        serde_json::Value::String(job.extract_subpath.clone().unwrap_or_default()),
    );

    let payload = serde_json::json!({
        "ref": cfg.github.ref_name,
        "inputs": inputs,
    });

    let resp = client
        .post(&api_url)
        .bearer_auth(token)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .json(&payload)
        .send()
        .await
        .context("failed calling GitHub Actions dispatch API")?;

    if resp.status().as_u16() == 204 || resp.status().is_success() {
        Ok(format!(
            "https://github.com/{}/actions/workflows/{}",
            cfg.github.repo.trim(),
            cfg.github.workflow.trim()
        ))
    } else {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("GitHub API error HTTP {}: {}", status, body);
    }
}

pub async fn list_github_runs(client: &Client, cfg: &AppConfig) -> Result<Vec<CloudRunInfo>> {
    if cfg.github.repo.trim().is_empty() {
        anyhow::bail!("github.repo is not configured");
    }
    let url = format!(
        "https://api.github.com/repos/{}/actions/workflows/{}/runs?per_page=10",
        cfg.github.repo.trim(),
        cfg.github.workflow.trim()
    );
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = cfg.github_token() {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("GitHub runs API error HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let mut runs = Vec::new();
    if let Some(arr) = json.get("workflow_runs").and_then(|v| v.as_array()) {
        for r in arr {
            runs.push(CloudRunInfo {
                id: r.get("id").and_then(|v| v.as_u64()).unwrap_or(0),
                status: r
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                conclusion: r
                    .get("conclusion")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                html_url: r
                    .get("html_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                created_at: r
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                display_title: r
                    .get("display_title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    Ok(runs)
}

pub async fn list_github_releases(
    client: &Client,
    cfg: &AppConfig,
) -> Result<Vec<CloudReleaseInfo>> {
    if cfg.github.repo.trim().is_empty() {
        anyhow::bail!("github.repo is not configured");
    }
    let url = format!(
        "https://api.github.com/repos/{}/releases?per_page=15",
        cfg.github.repo.trim()
    );
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = cfg.github_token() {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("GitHub releases API error HTTP {}", resp.status());
    }
    let json: serde_json::Value = resp.json().await?;
    let mut out = Vec::new();
    if let Some(arr) = json.as_array() {
        for rel in arr {
            let tag = rel
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let assets = rel
                .get("assets")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut manifest_url = None;
            let mut total_bytes = 0u64;
            for a in &assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                total_bytes += a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                if name.ends_with(".manifest.json") {
                    manifest_url = a
                        .get("browser_download_url")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                }
            }
            out.push(CloudReleaseInfo {
                tag_name: tag,
                name: rel
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                created_at: rel
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                html_url: rel
                    .get("html_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                manifest_url,
                asset_count: assets.len(),
                total_bytes,
            });
        }
    }
    Ok(out)
}
