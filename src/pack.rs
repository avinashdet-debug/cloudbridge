use crate::cache::ChunkCache;
use crate::manifest::{
    is_safe_rel_filename, is_valid_sha256, sanitize_filename, sha256_bytes, sha256_file,
    ChunkEntry, ChunkManifest, MANIFEST_VERSION,
};
use anyhow::{Context, Result};
use chrono::Utc;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Compresses `input_file` with zstd, splits into resumable SHA-256-indexed chunks,
/// writes `manifest.json` + chunk files into `out_dir`, and returns the manifest.
pub fn pack_file(
    input_file: &Path,
    out_dir: &Path,
    chunk_size_bytes: usize,
    zstd_level: i32,
    source_url: Option<String>,
    base_url: Option<String>,
    also_populate_cache: Option<&ChunkCache>,
) -> Result<(ChunkManifest, PathBuf)> {
    let chunk_size = chunk_size_bytes.max(64 * 1024);
    if !input_file.is_file() {
        anyhow::bail!("input file does not exist: {}", input_file.display());
    }
    std::fs::create_dir_all(out_dir)?;

    let file_name = input_file
        .file_name()
        .and_then(|s| s.to_str())
        .map(sanitize_filename)
        .unwrap_or_else(|| "file.bin".to_string());

    let (orig_hash, orig_size) = sha256_file(input_file)?;

    // Stream input -> zstd compressed temp file (works cleanly on large files).
    let tmp_zst = out_dir.join(format!("{}.packing.zst.tmp", file_name));
    {
        let mut src = std::fs::File::open(input_file)?;
        let dst = std::fs::File::create(&tmp_zst)?;
        let mut encoder = zstd::stream::Encoder::new(dst, zstd_level)
            .context("failed initializing zstd encoder")?;
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            encoder.write_all(&buf[..n])?;
        }
        encoder.finish()?;
    }

    let mut packed_file = std::fs::File::open(&tmp_zst)?;
    let mut chunks = Vec::new();
    let mut packed_size = 0u64;
    let mut chunk_buf = vec![0u8; chunk_size];
    let mut index = 0usize;

    loop {
        let mut filled = 0usize;
        while filled < chunk_buf.len() {
            let n = packed_file.read(&mut chunk_buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        let slice = &chunk_buf[..filled];
        let hash = sha256_bytes(slice);
        let chunk_file_name = format!("{}.part{:04}.cbchunk", file_name, index);
        let chunk_path = out_dir.join(&chunk_file_name);
        std::fs::write(&chunk_path, slice)
            .with_context(|| format!("failed writing chunk {}", chunk_path.display()))?;

        if let Some(cache) = also_populate_cache {
            cache.ensure_dirs()?;
            cache.put_verified(&hash, slice)?;
        }

        chunks.push(ChunkEntry {
            index,
            file_name: chunk_file_name,
            sha256: hash,
            size: filled as u64,
        });
        packed_size += filled as u64;
        index += 1;
    }

    drop(packed_file);
    let _ = std::fs::remove_file(&tmp_zst);

    let manifest = ChunkManifest {
        version: MANIFEST_VERSION,
        file_name: file_name.clone(),
        original_size: orig_size,
        original_sha256: orig_hash,
        packed_size,
        compression: "zstd".to_string(),
        chunk_size: chunk_size as u64,
        created_at: Utc::now(),
        source_url,
        base_url,
        chunks,
    };

    let manifest_path = out_dir.join(format!("{}.manifest.json", file_name));
    manifest.save_to_file(&manifest_path)?;

    if let Some(cache) = also_populate_cache {
        let cached_manifest = cache
            .manifests_root()
            .join(format!("{}.manifest.json", file_name));
        let _ = manifest.save_to_file(&cached_manifest);
    }

    Ok((manifest, manifest_path))
}

/// Reassembles & verifies a manifest from chunks already present in `cache`
/// and/or `chunk_source_dir` (e.g., USB drive or local Wi-Fi folder).
pub fn unpack_manifest(
    manifest: &ChunkManifest,
    out_dir: &Path,
    chunk_source_dir: Option<&Path>,
    cache: &ChunkCache,
) -> Result<(PathBuf, usize, usize)> {
    std::fs::create_dir_all(out_dir)?;
    let safe_name = sanitize_filename(&manifest.file_name);
    let tmp_packed = out_dir.join(format!("{}.assembled.tmp", safe_name));
    let tmp_out = out_dir.join(format!("{}.unpacking.tmp", safe_name));
    let final_out = out_dir.join(&safe_name);

    let mut from_cache = 0usize;
    let mut from_folder = 0usize;

    let mut ordered = manifest.chunks.clone();
    ordered.sort_by_key(|c| c.index);

    {
        let mut packed_writer = std::fs::File::create(&tmp_packed)?;
        for entry in &ordered {
            let bytes = if cache.has(&entry.sha256, Some(entry.size)) {
                let data = cache.read_chunk(&entry.sha256)?;
                let actual = sha256_bytes(&data);
                if actual.eq_ignore_ascii_case(&entry.sha256) {
                    from_cache += 1;
                    data
                } else {
                    read_chunk_from_folder(entry, chunk_source_dir, cache, &mut from_folder)?
                }
            } else {
                read_chunk_from_folder(entry, chunk_source_dir, cache, &mut from_folder)?
            };
            packed_writer.write_all(&bytes)?;
        }
        packed_writer.flush()?;
    }

    match manifest.compression.as_str() {
        "zstd" => {
            let res: Result<()> = (|| {
                let src = std::fs::File::open(&tmp_packed)?;
                let mut decoder = zstd::stream::Decoder::new(src)
                    .context("failed initializing zstd decoder")?;
                let mut dst = std::fs::File::create(&tmp_out)?;
                std::io::copy(&mut decoder, &mut dst)
                    .context("failed decompressing zstd payload")?;
                dst.flush()?;
                Ok(())
            })();
            let _ = std::fs::remove_file(&tmp_packed);
            if let Err(e) = res {
                let _ = std::fs::remove_file(&tmp_out);
                return Err(e);
            }
        }
        "none" | "" => {
            if tmp_out.exists() {
                let _ = std::fs::remove_file(&tmp_out);
            }
            std::fs::rename(&tmp_packed, &tmp_out)?;
        }
        other => {
            let _ = std::fs::remove_file(&tmp_packed);
            anyhow::bail!("unsupported compression format: {}", other);
        }
    }

    let (actual_hash, actual_size) = sha256_file(&tmp_out)?;
    if !actual_hash.eq_ignore_ascii_case(&manifest.original_sha256) {
        let _ = std::fs::remove_file(&tmp_out);
        anyhow::bail!(
            "final file SHA-256 mismatch! expected {}, got {}",
            manifest.original_sha256,
            actual_hash
        );
    }
    if actual_size != manifest.original_size {
        let _ = std::fs::remove_file(&tmp_out);
        anyhow::bail!(
            "final file size mismatch! expected {}, got {}",
            manifest.original_size,
            actual_size
        );
    }

    if final_out.exists() {
        let _ = std::fs::remove_file(&final_out);
    }
    std::fs::rename(&tmp_out, &final_out)?;

    Ok((final_out, from_cache, from_folder))
}

fn read_chunk_from_folder(
    entry: &ChunkEntry,
    chunk_source_dir: Option<&Path>,
    cache: &ChunkCache,
    from_folder: &mut usize,
) -> Result<Vec<u8>> {
    let dir = chunk_source_dir.ok_or_else(|| {
        anyhow::anyhow!(
            "missing chunk {} ({}) in local cache and no source folder provided",
            entry.index,
            entry.sha256
        )
    })?;
    if !is_safe_rel_filename(&entry.file_name) {
        anyhow::bail!("unsafe chunk filename in manifest: {}", entry.file_name);
    }
    if !is_valid_sha256(&entry.sha256) {
        anyhow::bail!("invalid sha256 hash in manifest: {}", entry.sha256);
    }
    let by_name = dir.join(&entry.file_name);
    let by_hash = dir.join(format!("{}.chunk", entry.sha256));
    let src_path = if by_name.is_file() {
        by_name
    } else if by_hash.is_file() {
        by_hash
    } else {
        anyhow::bail!(
            "chunk {} ({} / {}) not found in {}",
            entry.index,
            entry.file_name,
            entry.sha256,
            dir.display()
        );
    };
    let data = std::fs::read(&src_path)?;
    cache.put_verified(&entry.sha256, &data)?;
    *from_folder += 1;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_unpack_roundtrip_and_traversal_blocked() {
        let base = std::env::temp_dir().join(format!("cb_pack_test_{}", uuid::Uuid::new_v4().simple()));
        let out_chunks = base.join("chunks");
        let out_unpack = base.join("unpack");
        let cache = ChunkCache::new(base.join("cache"));
        std::fs::create_dir_all(&base).unwrap();

        let src = base.join("sample.bin");
        let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &payload).unwrap();

        let (manifest, _) = pack_file(&src, &out_chunks, 64 * 1024, 3, None, None, None).unwrap();
        let (reassembled, _, from_folder) =
            unpack_manifest(&manifest, &out_unpack, Some(&out_chunks), &cache).unwrap();
        assert!(from_folder > 0);
        assert_eq!(std::fs::read(reassembled).unwrap(), payload);

        // Traversal attempt in manifest chunk filename must fail cleanly.
        let mut evil = manifest.clone();
        evil.chunks[0].file_name = "../../escape.bin".to_string();
        assert!(unpack_manifest(&evil, &base.join("evil"), Some(&out_chunks), &ChunkCache::new(base.join("cache2"))).is_err());

        // Invalid SHA-256 hash must fail cleanly.
        let mut bad_hash = manifest;
        bad_hash.chunks[0].sha256 = "../bad".to_string();
        assert!(unpack_manifest(&bad_hash, &base.join("badhash"), Some(&out_chunks), &ChunkCache::new(base.join("cache3"))).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
