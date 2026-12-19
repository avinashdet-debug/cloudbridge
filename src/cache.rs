use crate::manifest::sha256_bytes;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Content-addressed chunk store using `<cache_dir>/chunks/<prefix>/<sha256>.chunk`.
/// Allows resuming downloads across dropped Wi-Fi connections and skipping chunks
/// already present locally (from prior downloads or indexed folders/USB drives).
#[derive(Debug, Clone)]
pub struct ChunkCache {
    root: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub cache_dir: String,
    pub chunk_count: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexReport {
    pub files_scanned: u64,
    pub chunks_indexed: u64,
    pub chunks_reused: u64,
    pub bytes_added: u64,
}

impl ChunkCache {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn chunks_root(&self) -> PathBuf {
        self.root.join("chunks")
    }

    pub fn manifests_root(&self) -> PathBuf {
        self.root.join("manifests")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(self.chunks_root())?;
        std::fs::create_dir_all(self.manifests_root())?;
        Ok(())
    }

    pub fn chunk_path(&self, hash: &str) -> PathBuf {
        let lower = hash.to_ascii_lowercase();
        let prefix = if lower.len() >= 2 { &lower[..2] } else { "00" };
        self.chunks_root()
            .join(prefix)
            .join(format!("{}.chunk", lower))
    }

    pub fn has(&self, hash: &str, expected_size: Option<u64>) -> bool {
        let p = self.chunk_path(hash);
        match std::fs::metadata(&p) {
            Ok(meta) if meta.is_file() => {
                if let Some(sz) = expected_size {
                    meta.len() == sz
                } else {
                    true
                }
            }
            _ => false,
        }
    }

    pub fn put_bytes(&self, data: &[u8]) -> Result<(String, bool)> {
        let hash = sha256_bytes(data);
        let path = self.chunk_path(&hash);
        if path.exists() {
            return Ok((hash, false));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let tmp = path.with_extension(format!("chunk.{}.tmp", &unique[..8]));
        std::fs::write(&tmp, data)
            .with_context(|| format!("failed writing chunk {}", tmp.display()))?;
        if path.exists() {
            let _ = std::fs::remove_file(&tmp);
            return Ok((hash, false));
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            if path.exists() {
                return Ok((hash, false));
            }
            return Err(e.into());
        }
        Ok((hash, true))
    }

    pub fn put_verified(&self, expected_hash: &str, data: &[u8]) -> Result<()> {
        let actual = sha256_bytes(data);
        if !actual.eq_ignore_ascii_case(expected_hash) {
            anyhow::bail!(
                "chunk hash mismatch: expected {}, got {}",
                expected_hash,
                actual
            );
        }
        let path = self.chunk_path(expected_hash);
        if path.exists() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let tmp = path.with_extension(format!("chunk.{}.tmp", &unique[..8]));
        std::fs::write(&tmp, data)?;
        if path.exists() {
            let _ = std::fs::remove_file(&tmp);
        } else if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            if !path.exists() {
                return Err(e.into());
            }
        }
        Ok(())
    }

    pub fn copy_in_verified(&self, src: &Path, expected_hash: &str) -> Result<()> {
        let data = std::fs::read(src)
            .with_context(|| format!("failed reading chunk source {}", src.display()))?;
        self.put_verified(expected_hash, &data)
    }

    pub fn read_chunk(&self, hash: &str) -> Result<Vec<u8>> {
        let path = self.chunk_path(hash);
        std::fs::read(&path).with_context(|| format!("missing cached chunk {}", path.display()))
    }

    /// Indexes files under `target` into fixed-size chunks in the local store.
    pub fn index_path(&self, target: &Path, chunk_size: usize) -> Result<IndexReport> {
        self.ensure_dirs()?;
        let mut report = IndexReport {
            files_scanned: 0,
            chunks_indexed: 0,
            chunks_reused: 0,
            bytes_added: 0,
        };
        let mut stack = vec![target.to_path_buf()];
        let mut buf = vec![0u8; chunk_size.max(64 * 1024)];

        while let Some(current) = stack.pop() {
            if current.is_dir() {
                for entry in std::fs::read_dir(&current)? {
                    let entry = entry?;
                    stack.push(entry.path());
                }
            } else if current.is_file() {
                report.files_scanned += 1;
                let mut f = std::fs::File::open(&current)?;
                loop {
                    let mut filled = 0usize;
                    while filled < buf.len() {
                        let n = f.read(&mut buf[filled..])?;
                        if n == 0 {
                            break;
                        }
                        filled += n;
                    }
                    if filled == 0 {
                        break;
                    }
                    let (_hash, inserted) = self.put_bytes(&buf[..filled])?;
                    if inserted {
                        report.chunks_indexed += 1;
                        report.bytes_added += filled as u64;
                    } else {
                        report.chunks_reused += 1;
                    }
                }
            }
        }
        Ok(report)
    }

    pub fn stats(&self) -> Result<CacheStats> {
        let mut count = 0u64;
        let mut bytes = 0u64;
        let chunks_dir = self.chunks_root();
        if chunks_dir.exists() {
            let mut stack = vec![chunks_dir];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let meta = entry.metadata()?;
                    if meta.is_dir() {
                        stack.push(entry.path());
                    } else if meta.is_file()
                        && entry.path().extension().and_then(|s| s.to_str()) == Some("chunk")
                    {
                        count += 1;
                        bytes += meta.len();
                    }
                }
            }
        }
        Ok(CacheStats {
            cache_dir: self.root.display().to_string(),
            chunk_count: count,
            total_bytes: bytes,
        })
    }

    pub fn list_manifests(&self) -> Result<Vec<String>> {
        let dir = self.manifests_root();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        Ok(names)
    }
}
