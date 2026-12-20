mod cache;
mod clipboard;
mod cloud;
mod config;
mod dash;
mod downloader;
mod ftp;
mod hls;
mod lan;
mod manifest;
mod metalink;
mod pack;
mod postprocess;
mod profiles;
mod qos;
mod spider;
mod sysinfo;
mod torrent;
mod tray;
mod ui;

use anyhow::Result;
use cache::ChunkCache;
use clap::{Parser, Subcommand};
use cloud::{bench_endpoints, list_github_releases, list_github_runs, submit_github_job, CloudJobRequest};
use config::{AppConfig, CloudEndpoint};
use downloader::{build_http_client, download_direct, pull_manifest, summarize_report, DownloadOptions};
use manifest::{format_bytes, ChunkManifest};
use pack::{pack_file, unpack_manifest};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "cloudbridge",
    version,
    about = "CloudBridge — Open-source multi-segment download manager with adaptive auto-tuning, temporary Wi-Fi auto-resume, cloud workers, and browser extensions."
)]
struct Cli {
    /// Optional path to config.toml
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Launch directly without subcommand to open the CloudBridge desktop window
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Create a default config.toml file
    Init {
        #[arg(long, default_value = "config.toml")]
        path: PathBuf,
    },
    /// Download any URL directly with parallel Range requests and Wi-Fi-drop resume
    Fetch {
        url: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[arg(short, long)]
        name: Option<String>,
        #[arg(short, long)]
        concurrency: Option<usize>,
        /// Verify this SHA-256 before replacing the destination, even for large files.
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Pull a cloud-prepared manifest.json (dedup cache -> optional LAN peer -> cloud)
    Pull {
        /// Manifest HTTP(S) URL or local path
        manifest: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Optional LAN/Wi-Fi peer URL (e.g. http://192.168.1.50:9090)
        #[arg(long)]
        lan_peer: Option<String>,
        #[arg(short, long)]
        concurrency: Option<usize>,
    },
    /// Dispatch a download job to your free GitHub Actions cloud worker
    CloudSubmit {
        url: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value_t = 16)]
        chunk_mb: u32,
        #[arg(long, default_value_t = 6)]
        zstd_level: i32,
        #[arg(long)]
        extract_subpath: Option<String>,
    },
    /// Show recent free cloud worker runs and release manifest URLs
    CloudStatus,
    /// Benchmark configured cloud/CDN/LAN endpoints to find the fastest server
    Bench {
        /// Optional extra URLs to benchmark alongside config.toml endpoints
        #[arg(long)]
        url: Vec<String>,
    },
    /// Compress a file with zstd and split into SHA-256 chunks + manifest.json
    Pack {
        input: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long, default_value_t = 16)]
        chunk_mb: usize,
        #[arg(long, default_value_t = 6)]
        zstd_level: i32,
        #[arg(long)]
        source_url: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        cache: bool,
    },
    /// Offline/USB sneakernet import: verify chunks, decompress zstd, and reassemble file
    Unpack {
        manifest: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Folder containing .cbchunk or <sha256>.chunk files (e.g. USB drive)
        #[arg(long)]
        chunks_dir: Option<PathBuf>,
    },
    /// Index existing local files into the content-addressed chunk cache
    CacheIndex {
        path: PathBuf,
        #[arg(long, default_value_t = 16)]
        chunk_mb: usize,
    },
    /// Show local chunk cache size and statistics
    CacheStats,
    /// Share cached chunks & manifests over local Wi-Fi / LAN (zero internet needed)
    ServeLan {
        #[arg(long, default_value = "0.0.0.0:9090")]
        bind: String,
    },
    /// Open the local offline-capable web dashboard
    Ui {
        #[arg(long, default_value_t = 8787)]
        port: u16,
        #[arg(long)]
        no_open: bool,
    },
    /// Forward a URL or magnet: link into CloudBridge's Download File Info dialog
    Capture {
        url: String,
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let cmd = cli.command.unwrap_or(Commands::Ui {
        port: 8787,
        no_open: false,
    });

    if let Commands::Init { path } = cmd {
        let cfg = AppConfig::default();
        cfg.save(&path)?;
        println!("Created config file at {}", path.display());
        return Ok(());
    }

    let cfg_path = cli.config.unwrap_or_else(AppConfig::default_config_path);
    let cfg = AppConfig::load(Some(&cfg_path))?;
    let cache = ChunkCache::new(cfg.cache_dir.clone());

    match cmd {
        Commands::Init { .. } => unreachable!(),
        Commands::Fetch {
            url,
            out,
            name,
            concurrency,
            sha256,
        } => {
            let client = build_http_client()?;
            let out_dir = out.unwrap_or_else(|| cfg.download_dir.clone());
            let opts = DownloadOptions {
                concurrency: concurrency.unwrap_or(cfg.concurrency),
                auto_tune: cfg.auto_concurrency,
                max_retries: cfg.max_retries,
                retry_backoff_secs: cfg.retry_backoff_secs,
                lan_peer_url: None,
                output_name: name,
                expected_sha256: sha256,
                ..Default::default()
            };
            println!("Downloading {} -> {}", url, out_dir.display());
            let report = download_direct(&client, &url, &out_dir, &opts, None).await?;
            println!("{}", summarize_report(&report));
        }
        Commands::Pull {
            manifest,
            out,
            lan_peer,
            concurrency,
        } => {
            let client = build_http_client()?;
            let out_dir = out.unwrap_or_else(|| cfg.download_dir.clone());
            let opts = DownloadOptions {
                concurrency: concurrency.unwrap_or(cfg.concurrency),
                auto_tune: false,
                max_retries: cfg.max_retries,
                retry_backoff_secs: cfg.retry_backoff_secs,
                lan_peer_url: lan_peer,
                output_name: None,
                ..Default::default()
            };
            println!("Pulling manifest {} -> {}", manifest, out_dir.display());
            let report = pull_manifest(&client, &manifest, &out_dir, &cache, &opts, None).await?;
            println!("{}", summarize_report(&report));
        }
        Commands::CloudSubmit {
            url,
            name,
            chunk_mb,
            zstd_level,
            extract_subpath,
        } => {
            let client = build_http_client()?;
            let job = CloudJobRequest {
                source_url: url,
                output_name: name,
                chunk_size_mb: chunk_mb,
                zstd_level,
                extract_subpath,
            };
            let actions_url = submit_github_job(&client, &cfg, &job).await?;
            println!("Dispatched free cloud worker job!");
            println!("Track progress at: {}", actions_url);
        }
        Commands::CloudStatus => {
            let client = build_http_client()?;
            println!("=== Recent Cloud Runs ===");
            match list_github_runs(&client, &cfg).await {
                Ok(runs) if runs.is_empty() => println!("No runs yet."),
                Ok(runs) => {
                    for r in runs {
                        println!(
                            "- [{} / {}] {} -> {}",
                            r.status,
                            r.conclusion.as_deref().unwrap_or("-"),
                            r.display_title,
                            r.html_url
                        );
                    }
                }
                Err(e) => println!("(unavailable: {})", e),
            }
            println!("\n=== Published Chunk Releases ===");
            match list_github_releases(&client, &cfg).await {
                Ok(rels) if rels.is_empty() => println!("No releases yet."),
                Ok(rels) => {
                    for rel in rels {
                        println!(
                            "- {} ({}, {} assets)",
                            rel.tag_name,
                            format_bytes(rel.total_bytes),
                            rel.asset_count
                        );
                        if let Some(m) = rel.manifest_url {
                            println!("  manifest: {}", m);
                        }
                    }
                }
                Err(e) => println!("(unavailable: {})", e),
            }
        }
        Commands::Bench { url } => {
            let client = build_http_client()?;
            let mut eps = cfg.endpoints.clone();
            for (i, u) in url.into_iter().enumerate() {
                eps.push(CloudEndpoint {
                    name: format!("Custom #{}", i + 1),
                    url: u,
                });
            }
            println!("Benchmarking {} endpoints on your current connection...", eps.len());
            let results = bench_endpoints(&client, &eps).await;
            println!("\n{:<28} {:<12} {:<14} Status", "Endpoint", "TTFB", "Speed");
            println!("{}", "-".repeat(72));
            for r in results {
                if r.ok {
                    println!(
                        "{:<28} {:<12} {:<14} OK",
                        r.name,
                        format!("{} ms", r.ttfb_ms.unwrap_or(0)),
                        format!("{:.2} Mbps", r.throughput_mbps.unwrap_or(0.0))
                    );
                } else {
                    println!(
                        "{:<28} {:<12} {:<14} ERR: {}",
                        r.name,
                        "-",
                        "-",
                        r.error.unwrap_or_default()
                    );
                }
            }
        }
        Commands::Pack {
            input,
            out,
            chunk_mb,
            zstd_level,
            source_url,
            base_url,
            cache: populate_cache,
        } => {
            let chunk_bytes = chunk_mb.max(1) * 1024 * 1024;
            let (manifest, manifest_path) = pack_file(
                &input,
                &out,
                chunk_bytes,
                zstd_level,
                source_url,
                base_url,
                if populate_cache { Some(&cache) } else { None },
            )?;
            println!(
                "Packed {} -> {} ({:.1}% saved, {} chunks)",
                format_bytes(manifest.original_size),
                format_bytes(manifest.packed_size),
                manifest.savings_pct(),
                manifest.chunks.len()
            );
            println!("Manifest: {}", manifest_path.display());
        }
        Commands::Unpack {
            manifest,
            out,
            chunks_dir,
        } => {
            let m = ChunkManifest::load_from_file(&manifest)?;
            let out_dir = out.unwrap_or_else(|| cfg.download_dir.clone());
            let src_dir = chunks_dir
                .or_else(|| manifest.parent().map(PathBuf::from));
            let (output_path, from_cache, from_folder) =
                unpack_manifest(&m, &out_dir, src_dir.as_deref(), &cache)?;
            println!(
                "Verified & unpacked {} ({}) [cache: {}, folder: {}]",
                output_path.display(),
                format_bytes(m.original_size),
                from_cache,
                from_folder
            );
        }
        Commands::CacheIndex { path, chunk_mb } => {
            let report = cache.index_path(&path, chunk_mb.max(1) * 1024 * 1024)?;
            println!(
                "Indexed {} files: {} new chunks ({}), {} already cached",
                report.files_scanned,
                report.chunks_indexed,
                format_bytes(report.bytes_added),
                report.chunks_reused
            );
        }
        Commands::CacheStats => {
            let s = cache.stats()?;
            println!("Cache dir:   {}", s.cache_dir);
            println!("Chunk count: {}", s.chunk_count);
            println!("Total size:  {}", format_bytes(s.total_bytes));
            let manifests = cache.list_manifests()?;
            println!("Manifests:   {}", manifests.len());
        }
        Commands::ServeLan { bind } => {
            lan::serve_lan(cache, &bind).await?;
        }
        Commands::Ui { port, no_open } => {
            ui::serve_ui(cfg, cache, port, !no_open, cfg_path).await?;
        }
        Commands::Capture { url, port } => {
            let trimmed = url.trim().to_string();
            if trimmed.is_empty() {
                anyhow::bail!("URL or magnet: link is required");
            }
            let client = build_http_client()?;
            let endpoint = format!("http://127.0.0.1:{}/api/extension/add", port);
            let payload = serde_json::json!({
                "url": trimmed,
                "confirm": true,
                "auto_tune": true,
                "concurrency": cfg.concurrency,
                "source": "os",
            });
            let send_once = || async {
                client
                    .post(&endpoint)
                    .json(&payload)
                    .timeout(std::time::Duration::from_secs(5))
                    .send()
                    .await
            };
            if send_once().await.is_ok() {
                return Ok(());
            }
            // Daemon not running yet — start it silently, wait for bind, then forward capture.
            let cfg_bg = cfg.clone();
            let cache_bg = cache.clone();
            let srv = tokio::spawn(async move {
                let _ = ui::serve_ui(cfg_bg, cache_bg, port, false, cfg_path).await;
            });
            for _ in 0..25 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                if send_once().await.is_ok() {
                    break;
                }
            }
            let _ = srv.await;
        }
    }

    Ok(())
}
