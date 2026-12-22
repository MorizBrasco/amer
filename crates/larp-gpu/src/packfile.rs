// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! 4-shard `zstd-1` + CRC32 crash-safe append-only packfile store.
//!
//! Designed to coexist additively beside existing loose-file caches without
//! ever deleting or modifying legacy loose entries:
//! - Four shards (`pack-0.amrp` .. `pack-3.amrp`), keyed by hash nibble (`0..4`).
//! - File header: `[magic: 8 ("AMRPACK1"), version: u32 (1), shard_id: u32 (0..4)]`.
//! - Record layout:
//!   `[magic: 4 ("AREC"), key_len: u32, uncompressed_len: u32, compressed_len: u32,
//!     payload_crc32: u32, flags: u32, header_crc32: u32, key: [u8; key_len],
//!     payload: [u8; compressed_len]]`.
//! - Startup tail scan validates each record's magic, bounds, and `header_crc32`,
//!   stopping cleanly at the last valid record boundary (`valid_end`) so any
//!   truncated trailing record from a crash is ignored and overwritten on the
//!   next append.
//! - Every read performs a single stateless positional read (`seek_read`) with
//!   no shared cursor lock, verifies `header_crc32`, key equality, `zstd`
//!   decompression (when `FLAG_ZSTD` is set), exact `uncompressed_len`, and
//!   IEEE `CRC32` of the uncompressed payload. Any mismatch returns
//!   [`PackRead::Corrupt`] so callers fall back seamlessly to loose files or
//!   recompilation.
//! - Cross-process writes are serialized via a dedicated per-shard `.lock` file
//!   so Windows mandatory byte-range locks never interfere with concurrent
//!   positional reads on `.amrp`.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub(crate) const SHARD_COUNT: usize = 4;

const FILE_MAGIC: &[u8; 8] = b"AMRPACK1";
const FILE_VERSION: u32 = 1;
const FILE_HEADER_LEN: usize = 16;

const IDX_MAGIC: &[u8; 8] = b"AMRIDX01";
const IDX_VERSION: u32 = 1;
const IDX_HEADER_LEN: usize = 16;
const IDX_REC_HEADER_LEN: usize = 20;

const REC_MAGIC: &[u8; 4] = b"AREC";
const REC_HEADER_LEN: usize = 28;

const FLAG_RAW: u32 = 0;
const FLAG_ZSTD: u32 = 1;
const ZSTD_LEVEL: i32 = 1;

const MAX_KEY_LEN: usize = 256;
const MAX_PAYLOAD_LEN: usize = 128 << 20; // 128 MiB safety cap

/// Whether sharded packfiles are enabled (`LARP_CACHE_PACK=0|off|false|no`
/// disables them and falls back strictly to legacy loose files).
pub(crate) fn pack_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_pack_switch(std::env::var("LARP_CACHE_PACK").ok().as_deref()))
}

fn parse_pack_switch(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

/// Maps a cache key (typically a hex digest) to shard index `0..SHARD_COUNT`.
pub(crate) fn shard_for_key(key: &str) -> usize {
    let b = key.as_bytes().first().copied().unwrap_or(0);
    let nibble = match b {
        b'0'..=b'9' => (b - b'0') as usize,
        b'a'..=b'f' => (b - b'a' + 10) as usize,
        b'A'..=b'F' => (b - b'A' + 10) as usize,
        _ => b as usize,
    };
    nibble & (SHARD_COUNT - 1)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PackRead {
    Hit(Vec<u8>),
    Miss,
    Corrupt,
}

#[derive(Clone, Copy, Debug)]
struct RecordLoc {
    offset: u64,
    total_len: usize,
}

#[derive(Default)]
struct ShardIndex {
    entries: HashMap<String, RecordLoc>,
    valid_end: u64,
    reader: Option<Arc<File>>,
}

struct Shard {
    id: u32,
    path: PathBuf,
    idx_path: PathBuf,
    lock_path: PathBuf,
    index: RwLock<ShardIndex>,
    write_mu: Mutex<()>,
}

/// Four-shard `zstd-1` + CRC32 packfile store anchored in a directory.
pub(crate) struct PackStore {
    dir: PathBuf,
    shards: [Shard; SHARD_COUNT],
}

impl PackStore {
    /// Opens an existing packfile store in `dir` (or prepares it lazily if no
    /// packfiles exist yet). Existing shard files are scanned for valid
    /// records; any truncated trailing record is cleanly ignored.
    pub(crate) fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let shards = std::array::from_fn(|i| {
            let id = i as u32;
            let path = dir.join(format!("pack-{i}.amrp"));
            let idx_path = dir.join(format!("pack-{i}.amri"));
            let lock_path = dir.join(format!("pack-{i}.lock"));
            Shard {
                id,
                path,
                idx_path,
                lock_path,
                index: RwLock::new(ShardIndex::default()),
                write_mu: Mutex::new(()),
            }
        });
        std::thread::scope(|s| {
            for shard in &shards {
                let dir_ref = &dir;
                s.spawn(move || {
                    if let Err(error) = shard.load_existing(dir_ref) {
                        tracing::warn!(
                            shard = shard.id,
                            path = %shard.path.display(),
                            %error,
                            "packfile: failed to scan existing shard, will treat as empty"
                        );
                    }
                });
            }
        });
        Ok(Self { dir, shards })
    }

    #[cfg(test)]
    pub(crate) fn shard_path(&self, shard: usize) -> PathBuf {
        self.shards[shard].path.clone()
    }

    /// Returns `true` if `key` is indexed in its shard (O(1), zero disk I/O).
    pub(crate) fn contains(&self, key: &str) -> bool {
        let shard = &self.shards[shard_for_key(key)];
        shard
            .index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .contains_key(key)
    }

    /// Reads and verifies `key` from its shard.
    pub(crate) fn get(&self, key: &str) -> PackRead {
        let shard = &self.shards[shard_for_key(key)];
        let (loc, reader) = {
            let idx = shard.index.read().unwrap_or_else(|e| e.into_inner());
            let Some(&loc) = idx.entries.get(key) else {
                return PackRead::Miss;
            };
            let Some(reader) = idx.reader.as_ref().map(Arc::clone) else {
                return PackRead::Miss;
            };
            (loc, reader)
        };

        let mut buf = vec![0u8; loc.total_len];
        if read_exact_at(&reader, loc.offset, &mut buf).is_err() {
            return PackRead::Corrupt;
        }
        decode_and_verify_record(&buf, key)
    }

    /// Appends `key -> payload` to its shard with `zstd-1` compression and
    /// CRC32 integrity protection. Returns the number of bytes written to disk.
    pub(crate) fn put(&self, key: &str, payload: &[u8]) -> io::Result<usize> {
        if key.is_empty() || key.len() > MAX_KEY_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "packfile key length out of bounds",
            ));
        }
        if payload.len() > MAX_PAYLOAD_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "packfile payload exceeds maximum size",
            ));
        }

        // Compress and build the full framed record outside all locks.
        let record = build_record(key, payload)?;
        let record_len = record.len();

        let shard = &self.shards[shard_for_key(key)];
        let _write_guard = shard.write_mu.lock().unwrap_or_else(|e| e.into_inner());
        let _proc_lock = acquire_process_lock(&self.dir, &shard.lock_path)?;

        let mut file = open_rw(&shard.path)?;
        let file_len = file.metadata()?.len();

        // Determine current valid_end, ensuring header exists and catching up
        // if another process appended since our last scan.
        let mut valid_end = {
            let idx = shard.index.read().unwrap_or_else(|e| e.into_inner());
            idx.valid_end
        };

        if file_len == 0 || valid_end == 0 {
            if file_len >= FILE_HEADER_LEN as u64 && verify_file_header(&mut file, shard.id)? {
                let (ordered, end) = scan_records(&mut file, FILE_HEADER_LEN as u64, file_len)?;
                let mut idx = shard.index.write().unwrap_or_else(|e| e.into_inner());
                for (k, loc) in &ordered {
                    idx.entries.insert(k.clone(), *loc);
                }
                idx.valid_end = end;
                valid_end = end;
                let _ = rewrite_sidecar_index(&shard.idx_path, shard.id, &ordered);
            } else {
                // Brand-new or damaged header: initialize fresh header at offset 0.
                file.seek(SeekFrom::Start(0))?;
                file.set_len(0)?;
                file.write_all(&encode_file_header(shard.id))?;
                file.flush()?;
                let _ = rewrite_sidecar_index(&shard.idx_path, shard.id, &[]);
                let mut idx = shard.index.write().unwrap_or_else(|e| e.into_inner());
                idx.entries.clear();
                idx.valid_end = FILE_HEADER_LEN as u64;
                valid_end = FILE_HEADER_LEN as u64;
            }
        } else if file_len > valid_end {
            // Another process may have appended records; catch up cleanly.
            let (ordered, end) = scan_records(&mut file, valid_end, file_len)?;
            if end > valid_end {
                let mut idx = shard.index.write().unwrap_or_else(|e| e.into_inner());
                for (k, loc) in ordered {
                    idx.entries.insert(k, loc);
                }
                idx.valid_end = end;
                valid_end = end;
            }
        }

        // Write the complete record at `valid_end` (cleanly overwriting any
        // dead truncated tail from a previous crash) and flush.
        let offset = valid_end;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&record)?;
        file.flush()?;
        let new_end = offset + record_len as u64;
        let loc = RecordLoc {
            offset,
            total_len: record_len,
        };
        let _ = append_sidecar_entry(&shard.idx_path, shard.id, key, loc);

        let mut idx = shard.index.write().unwrap_or_else(|e| e.into_inner());
        if idx.reader.is_none() {
            idx.reader = open_readonly(&shard.path).ok().map(Arc::new);
        }
        idx.entries.insert(key.to_owned(), loc);
        idx.valid_end = new_end;

        Ok(record_len)
    }

    /// Persists `key -> payload` only if `key` is not already present in the
    /// shard. Returns `Ok(true)` if present/persisted, `Ok(false)` on error.
    pub(crate) fn put_if_absent(&self, key: &str, payload: &[u8]) -> io::Result<bool> {
        if self.contains(key) {
            return Ok(true);
        }
        self.put(key, payload)?;
        Ok(true)
    }
}

impl Shard {
    fn load_existing(&self, dir: &Path) -> io::Result<()> {
        if !self.path.is_file() {
            return Ok(());
        }
        let mut file = open_readonly(&self.path)?;
        let file_len = file.metadata()?.len();
        if file_len < FILE_HEADER_LEN as u64 {
            return Ok(());
        }
        if !verify_file_header(&mut file, self.id)? {
            return Ok(());
        }

        let (entries, valid_end) =
            if let Some((mut entries, idx_valid_end, idx_valid_bytes, had_garbage)) =
                load_sidecar_index(&self.idx_path, self.id, file_len, &mut file)
            {
                let mut valid_end = idx_valid_end;
                let mut tail_ordered = Vec::new();
                if idx_valid_end < file_len {
                    let (tail, new_end) = scan_records(&mut file, idx_valid_end, file_len)?;
                    if new_end > idx_valid_end {
                        for (k, loc) in &tail {
                            entries.insert(k.clone(), *loc);
                        }
                        valid_end = new_end;
                        tail_ordered = tail;
                    }
                }
                if had_garbage || !tail_ordered.is_empty() {
                    if let Ok(_proc_lock) = acquire_process_lock(dir, &self.lock_path) {
                        let _ = repair_sidecar_tail(
                            &self.idx_path,
                            idx_valid_bytes,
                            &tail_ordered,
                        );
                    }
                }
                (entries, valid_end)
            } else {
                let (ordered, valid_end) = scan_records(&mut file, FILE_HEADER_LEN as u64, file_len)?;
                if let Ok(_proc_lock) = acquire_process_lock(dir, &self.lock_path) {
                    let _ = rewrite_sidecar_index(&self.idx_path, self.id, &ordered);
                }
                let mut entries = HashMap::with_capacity(ordered.len());
                for (k, loc) in ordered {
                    entries.insert(k, loc);
                }
                (entries, valid_end)
            };

        let mut idx = self.index.write().unwrap_or_else(|e| e.into_inner());
        idx.entries = entries;
        idx.valid_end = valid_end;
        idx.reader = Some(Arc::new(file));
        Ok(())
    }
}

fn encode_file_header(shard_id: u32) -> [u8; FILE_HEADER_LEN] {
    let mut hdr = [0u8; FILE_HEADER_LEN];
    hdr[..8].copy_from_slice(FILE_MAGIC);
    hdr[8..12].copy_from_slice(&FILE_VERSION.to_le_bytes());
    hdr[12..16].copy_from_slice(&shard_id.to_le_bytes());
    hdr
}

fn verify_file_header(file: &mut File, expected_shard_id: u32) -> io::Result<bool> {
    file.seek(SeekFrom::Start(0))?;
    let mut hdr = [0u8; FILE_HEADER_LEN];
    if file.read_exact(&mut hdr).is_err() {
        return Ok(false);
    }
    let version = u32::from_le_bytes(hdr[8..12].try_into().unwrap_or_default());
    let shard_id = u32::from_le_bytes(hdr[12..16].try_into().unwrap_or_default());
    Ok(&hdr[..8] == FILE_MAGIC && version == FILE_VERSION && shard_id == expected_shard_id)
}

fn header_crc32(prefix24: &[u8], key: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(prefix24);
    hasher.update(key);
    hasher.finalize()
}

fn build_record(key: &str, payload: &[u8]) -> io::Result<Vec<u8>> {
    let payload_crc32 = crc32fast::hash(payload);
    let uncompressed_len = u32::try_from(payload.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "packfile payload exceeds u32")
    })?;
    let key_bytes = key.as_bytes();
    let key_len = u32::try_from(key_bytes.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "packfile key exceeds u32")
    })?;

    let compressed = zstd::bulk::compress(payload, ZSTD_LEVEL).ok();
    let (flags, body): (u32, &[u8]) = match &compressed {
        Some(c) if c.len() < payload.len() => (FLAG_ZSTD, c.as_slice()),
        _ => (FLAG_RAW, payload),
    };
    let compressed_len = u32::try_from(body.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "packfile body exceeds u32")
    })?;

    let mut out = Vec::with_capacity(REC_HEADER_LEN + key_bytes.len() + body.len());
    out.extend_from_slice(REC_MAGIC);
    out.extend_from_slice(&key_len.to_le_bytes());
    out.extend_from_slice(&uncompressed_len.to_le_bytes());
    out.extend_from_slice(&compressed_len.to_le_bytes());
    out.extend_from_slice(&payload_crc32.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    let hcrc = header_crc32(&out[..24], key_bytes);
    out.extend_from_slice(&hcrc.to_le_bytes());
    out.extend_from_slice(key_bytes);
    out.extend_from_slice(body);
    Ok(out)
}

fn decode_and_verify_record(buf: &[u8], expected_key: &str) -> PackRead {
    if buf.len() < REC_HEADER_LEN {
        return PackRead::Corrupt;
    }
    if &buf[..4] != REC_MAGIC {
        return PackRead::Corrupt;
    }
    let key_len = u32::from_le_bytes(buf[4..8].try_into().unwrap_or_default()) as usize;
    let uncompressed_len = u32::from_le_bytes(buf[8..12].try_into().unwrap_or_default()) as usize;
    let compressed_len = u32::from_le_bytes(buf[12..16].try_into().unwrap_or_default()) as usize;
    let payload_crc32 = u32::from_le_bytes(buf[16..20].try_into().unwrap_or_default());
    let flags = u32::from_le_bytes(buf[20..24].try_into().unwrap_or_default());
    let stored_hcrc = u32::from_le_bytes(buf[24..28].try_into().unwrap_or_default());

    if key_len == 0
        || key_len > MAX_KEY_LEN
        || uncompressed_len > MAX_PAYLOAD_LEN
        || compressed_len > MAX_PAYLOAD_LEN
        || (flags != FLAG_RAW && flags != FLAG_ZSTD)
    {
        return PackRead::Corrupt;
    }
    let Some(expected_total) = REC_HEADER_LEN
        .checked_add(key_len)
        .and_then(|n| n.checked_add(compressed_len))
    else {
        return PackRead::Corrupt;
    };
    if buf.len() != expected_total {
        return PackRead::Corrupt;
    }

    let key_slice = &buf[REC_HEADER_LEN..REC_HEADER_LEN + key_len];
    if header_crc32(&buf[..24], key_slice) != stored_hcrc {
        return PackRead::Corrupt;
    }
    if key_slice != expected_key.as_bytes() {
        return PackRead::Corrupt;
    }

    let body = &buf[REC_HEADER_LEN + key_len..];
    let payload = if flags == FLAG_ZSTD {
        match zstd::bulk::decompress(body, uncompressed_len) {
            Ok(data) if data.len() == uncompressed_len => data,
            _ => return PackRead::Corrupt,
        }
    } else {
        if body.len() != uncompressed_len {
            return PackRead::Corrupt;
        }
        body.to_vec()
    };

    if crc32fast::hash(&payload) != payload_crc32 {
        return PackRead::Corrupt;
    }
    PackRead::Hit(payload)
}

fn encode_idx_header(shard_id: u32) -> [u8; IDX_HEADER_LEN] {
    let mut hdr = [0u8; IDX_HEADER_LEN];
    hdr[..8].copy_from_slice(IDX_MAGIC);
    hdr[8..12].copy_from_slice(&IDX_VERSION.to_le_bytes());
    hdr[12..16].copy_from_slice(&shard_id.to_le_bytes());
    hdr
}

fn idx_entry_crc32(prefix16: &[u8], key: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(prefix16);
    hasher.update(key);
    hasher.finalize()
}

fn encode_idx_entry(out: &mut Vec<u8>, key: &str, loc: RecordLoc) {
    let key_bytes = key.as_bytes();
    let start = out.len();
    out.extend_from_slice(&loc.offset.to_le_bytes());
    out.extend_from_slice(&(loc.total_len as u32).to_le_bytes());
    out.extend_from_slice(&(key_bytes.len() as u32).to_le_bytes());
    let crc = idx_entry_crc32(&out[start..start + 16], key_bytes);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(key_bytes);
}

fn rewrite_sidecar_index(
    idx_path: &Path,
    shard_id: u32,
    ordered: &[(String, RecordLoc)],
) -> io::Result<()> {
    let mut buf = Vec::with_capacity(IDX_HEADER_LEN + ordered.len() * (IDX_REC_HEADER_LEN + 64));
    buf.extend_from_slice(&encode_idx_header(shard_id));
    for (k, loc) in ordered {
        encode_idx_entry(&mut buf, k, *loc);
    }
    let mut file = open_rw(idx_path)?;
    file.seek(SeekFrom::Start(0))?;
    file.set_len(0)?;
    file.write_all(&buf)?;
    file.flush()?;
    Ok(())
}

fn repair_sidecar_tail(
    idx_path: &Path,
    valid_bytes: u64,
    tail: &[(String, RecordLoc)],
) -> io::Result<()> {
    let mut file = open_rw(idx_path)?;
    file.set_len(valid_bytes)?;
    if !tail.is_empty() {
        let mut buf = Vec::with_capacity(tail.len() * (IDX_REC_HEADER_LEN + 64));
        for (k, loc) in tail {
            encode_idx_entry(&mut buf, k, *loc);
        }
        file.seek(SeekFrom::Start(valid_bytes))?;
        file.write_all(&buf)?;
    }
    file.flush()?;
    Ok(())
}

fn append_sidecar_entry(
    idx_path: &Path,
    shard_id: u32,
    key: &str,
    loc: RecordLoc,
) -> io::Result<()> {
    if !idx_path.is_file() {
        if loc.offset != FILE_HEADER_LEN as u64 {
            // Existing `.amrp` without a sidecar index yet; leave absent so next open rebuilds cleanly.
            return Ok(());
        }
        let mut buf = Vec::with_capacity(IDX_HEADER_LEN + IDX_REC_HEADER_LEN + key.len());
        buf.extend_from_slice(&encode_idx_header(shard_id));
        encode_idx_entry(&mut buf, key, loc);
        let mut file = open_rw(idx_path)?;
        file.seek(SeekFrom::Start(0))?;
        file.set_len(0)?;
        file.write_all(&buf)?;
        file.flush()?;
        return Ok(());
    }
    let mut file = open_rw(idx_path)?;
    let len = file.metadata()?.len();
    if len < IDX_HEADER_LEN as u64 {
        return Ok(());
    }
    let mut buf = Vec::with_capacity(IDX_REC_HEADER_LEN + key.len());
    encode_idx_entry(&mut buf, key, loc);
    file.seek(SeekFrom::End(0))?;
    file.write_all(&buf)?;
    file.flush()?;
    Ok(())
}

fn verify_record_header_at(file: &mut File, loc: RecordLoc, expected_key: &str) -> bool {
    let key_len = expected_key.len();
    if key_len == 0 || key_len > MAX_KEY_LEN || loc.total_len < REC_HEADER_LEN + key_len {
        return false;
    }
    let mut buf = vec![0u8; REC_HEADER_LEN + key_len];
    if file.seek(SeekFrom::Start(loc.offset)).is_err() || file.read_exact(&mut buf).is_err() {
        return false;
    }
    if &buf[..4] != REC_MAGIC {
        return false;
    }
    let stored_key_len = u32::from_le_bytes(buf[4..8].try_into().unwrap_or_default()) as usize;
    let compressed_len = u32::from_le_bytes(buf[12..16].try_into().unwrap_or_default()) as usize;
    let stored_hcrc = u32::from_le_bytes(buf[24..28].try_into().unwrap_or_default());
    if stored_key_len != key_len {
        return false;
    }
    if REC_HEADER_LEN + key_len + compressed_len != loc.total_len {
        return false;
    }
    let key_slice = &buf[REC_HEADER_LEN..REC_HEADER_LEN + key_len];
    key_slice == expected_key.as_bytes() && header_crc32(&buf[..24], key_slice) == stored_hcrc
}

/// Attempts to load a shard index from its compact sidecar `.amri` file.
/// Returns `Some((entries, pack_valid_end, idx_valid_bytes, had_trailing_garbage))`
/// only when header, CRC32s, monotonic bounds, and `.amrp` spot-checks all pass.
fn load_sidecar_index(
    idx_path: &Path,
    expected_shard_id: u32,
    pack_file_len: u64,
    pack_file: &mut File,
) -> Option<(HashMap<String, RecordLoc>, u64, u64, bool)> {
    let raw = std::fs::read(idx_path).ok()?;
    if raw.len() < IDX_HEADER_LEN {
        return None;
    }
    if &raw[..8] != IDX_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(raw[8..12].try_into().ok()?);
    let shard_id = u32::from_le_bytes(raw[12..16].try_into().ok()?);
    if version != IDX_VERSION || shard_id != expected_shard_id {
        return None;
    }

    let mut entries = HashMap::new();
    let mut pos = IDX_HEADER_LEN;
    let mut pack_valid_end = FILE_HEADER_LEN as u64;
    let mut first_rec: Option<(String, RecordLoc)> = None;
    let mut last_rec: Option<(String, RecordLoc)> = None;
    let mut had_garbage = false;

    while pos < raw.len() {
        if pos + IDX_REC_HEADER_LEN > raw.len() {
            had_garbage = true;
            break;
        }
        let offset = u64::from_le_bytes(raw[pos..pos + 8].try_into().ok()?);
        let total_len = u32::from_le_bytes(raw[pos + 8..pos + 12].try_into().ok()?) as usize;
        let key_len = u32::from_le_bytes(raw[pos + 12..pos + 16].try_into().ok()?) as usize;
        let stored_crc = u32::from_le_bytes(raw[pos + 16..pos + 20].try_into().ok()?);

        if key_len == 0
            || key_len > MAX_KEY_LEN
            || total_len < REC_HEADER_LEN + key_len
            || pos + IDX_REC_HEADER_LEN + key_len > raw.len()
        {
            had_garbage = true;
            break;
        }
        let key_slice = &raw[pos + IDX_REC_HEADER_LEN..pos + IDX_REC_HEADER_LEN + key_len];
        if idx_entry_crc32(&raw[pos..pos + 16], key_slice) != stored_crc {
            had_garbage = true;
            break;
        }
        let Ok(key) = std::str::from_utf8(key_slice) else {
            had_garbage = true;
            break;
        };
        let Some(end) = offset.checked_add(total_len as u64) else {
            return None;
        };
        if offset < pack_valid_end || end > pack_file_len {
            // Sidecar does not match `.amrp` bounds (e.g. `.amrp` replaced/truncated).
            return None;
        }
        let loc = RecordLoc { offset, total_len };
        let key_owned = key.to_owned();
        if first_rec.is_none() {
            first_rec = Some((key_owned.clone(), loc));
        }
        last_rec = Some((key_owned.clone(), loc));
        entries.insert(key_owned, loc);
        pack_valid_end = end;
        pos += IDX_REC_HEADER_LEN + key_len;
    }

    if let Some((ref k, loc)) = first_rec {
        if !verify_record_header_at(pack_file, loc, k) {
            return None;
        }
    }
    if let Some((ref k, loc)) = last_rec {
        if !verify_record_header_at(pack_file, loc, k) {
            return None;
        }
    }

    Some((entries, pack_valid_end, pos as u64, had_garbage))
}

/// Scans sequential records starting at `start_offset` up to `file_len`.
/// Cleanly stops at the first truncated or corrupted trailing record, returning
/// all valid records seen before that boundary in offset order and the exact `valid_end` offset.
fn scan_records(
    file: &mut File,
    start_offset: u64,
    file_len: u64,
) -> io::Result<(Vec<(String, RecordLoc)>, u64)> {
    let mut entries = Vec::new();
    let mut offset = start_offset;
    let mut hdr = [0u8; REC_HEADER_LEN];
    let mut key_buf = Vec::with_capacity(64);

    while offset + REC_HEADER_LEN as u64 <= file_len {
        file.seek(SeekFrom::Start(offset))?;
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        if &hdr[..4] != REC_MAGIC {
            break;
        }
        let key_len = u32::from_le_bytes(hdr[4..8].try_into().unwrap_or_default()) as usize;
        let uncompressed_len =
            u32::from_le_bytes(hdr[8..12].try_into().unwrap_or_default()) as usize;
        let compressed_len =
            u32::from_le_bytes(hdr[12..16].try_into().unwrap_or_default()) as usize;
        let flags = u32::from_le_bytes(hdr[20..24].try_into().unwrap_or_default());
        let stored_hcrc = u32::from_le_bytes(hdr[24..28].try_into().unwrap_or_default());

        if key_len == 0
            || key_len > MAX_KEY_LEN
            || uncompressed_len > MAX_PAYLOAD_LEN
            || compressed_len > MAX_PAYLOAD_LEN
            || (flags != FLAG_RAW && flags != FLAG_ZSTD)
        {
            break;
        }
        let Some(total_len) = REC_HEADER_LEN
            .checked_add(key_len)
            .and_then(|n| n.checked_add(compressed_len))
        else {
            break;
        };
        let Some(next_offset) = offset.checked_add(total_len as u64) else {
            break;
        };
        if next_offset > file_len {
            // Truncated trailing record from a crash: stop cleanly here.
            break;
        }

        key_buf.resize(key_len, 0);
        if file.read_exact(&mut key_buf).is_err() {
            break;
        }
        if header_crc32(&hdr[..24], &key_buf) != stored_hcrc {
            break;
        }
        let Ok(key) = std::str::from_utf8(&key_buf) else {
            break;
        };

        entries.push((
            key.to_owned(),
            RecordLoc {
                offset,
                total_len,
            },
        ));
        offset = next_offset;
    }

    Ok((entries, offset))
}

fn open_readonly(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Share read/write/delete so concurrent writers never collide with readers.
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    opts.open(path)
}

fn open_rw(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    opts.open(path)
}

fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !buf.is_empty() {
            let n = file.seek_read(buf, offset)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in packfile",
                ));
            }
            offset += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (file, offset, buf);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "positional read unsupported on this target",
        ))
    }
}

struct ProcessLock {
    file: File,
}

#[cfg(windows)]
fn acquire_process_lock(dir: &Path, lock_path: &Path) -> io::Result<ProcessLock> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LockFileEx};
    use windows_sys::Win32::System::IO::OVERLAPPED;

    std::fs::create_dir_all(dir)?;
    let file = open_rw(lock_path)?;
    // SAFETY: `OVERLAPPED` is a plain Win32 struct zero-initialized for byte offset 0.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle owned by `file`; blocks until exclusive lock on byte 0 is acquired.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessLock { file })
}

#[cfg(windows)]
impl Drop for ProcessLock {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
        use windows_sys::Win32::System::IO::OVERLAPPED;

        // SAFETY: `OVERLAPPED` is a plain Win32 struct zero-initialized for byte offset 0.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        // SAFETY: unlocks the byte-0 lock acquired in `acquire_process_lock`.
        unsafe {
            let _ = UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &mut overlapped);
        }
    }
}

#[cfg(not(windows))]
fn acquire_process_lock(dir: &Path, lock_path: &Path) -> io::Result<ProcessLock> {
    std::fs::create_dir_all(dir)?;
    let file = open_rw(lock_path)?;
    Ok(ProcessLock { file })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "amer-packfile-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pack_switch_parses_defaults_and_opt_out() {
        assert!(parse_pack_switch(None));
        assert!(parse_pack_switch(Some("")));
        assert!(parse_pack_switch(Some("1")));
        assert!(parse_pack_switch(Some("true")));
        assert!(!parse_pack_switch(Some("0")));
        assert!(!parse_pack_switch(Some("off")));
        assert!(!parse_pack_switch(Some("FALSE")));
        assert!(!parse_pack_switch(Some(" no ")));
    }

    #[test]
    fn roundtrip_across_all_four_shards_with_real_compression() {
        let tmp = TempDir::new("roundtrip");
        let store = PackStore::open(&tmp.0).unwrap();

        // Keys specifically chosen to hit shards 0, 1, 2, 3.
        let keys = [
            "00deadbeef000001",
            "11deadbeef000002",
            "22deadbeef000003",
            "33deadbeef000004",
        ];
        // Realistic compressible DXIL-like payload (64 KiB repetitive blocks).
        let mut raw_total = 0usize;
        let mut written_total = 0usize;
        let mut payloads = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(shard_for_key(key), i);
            let mut data = Vec::with_capacity(64 * 1024);
            for block in 0..1024u32 {
                data.extend_from_slice(b"DXBC");
                data.extend_from_slice(&(i as u32).to_le_bytes());
                data.extend_from_slice(&(block & 0xF).to_le_bytes());
                data.extend_from_slice(&[0x55u8; 52]);
            }
            raw_total += data.len();
            written_total += store.put(key, &data).unwrap();
            payloads.push(data);
        }

        // Verify real zstd-1 compression occurred (well under 25% of raw size).
        assert!(
            written_total < raw_total / 4,
            "expected zstd-1 compression: written={written_total} raw={raw_total}"
        );

        // Reopen from disk to prove cold startup scan indexes all 4 shards.
        let reopened = PackStore::open(&tmp.0).unwrap();
        for (key, expected) in keys.iter().zip(&payloads) {
            assert!(reopened.contains(key));
            assert_eq!(reopened.get(key), PackRead::Hit(expected.clone()));
        }
        assert_eq!(reopened.get("00missing"), PackRead::Miss);
    }

    #[test]
    fn bit_flip_corruption_detected_by_crc32_and_truncated_tail_ignored() {
        let tmp = TempDir::new("corrupt");
        let store = PackStore::open(&tmp.0).unwrap();

        let k1 = "0a00000000000001";
        let k2 = "0b00000000000002";
        let p1 = b"first-valid-shader-payload-repeated-repeated-repeated-repeated".to_vec();
        let p2 = b"second-valid-shader-payload-repeated-repeated-repeated-repeated".to_vec();
        store.put(k1, &p1).unwrap();
        store.put(k2, &p2).unwrap();

        let shard_path = store.shard_path(shard_for_key(k1));
        assert_eq!(shard_for_key(k1), shard_for_key(k2));

        // 1. Append a simulated crash-truncated trailing record.
        {
            let mut f = OpenOptions::new().append(true).open(&shard_path).unwrap();
            f.write_all(REC_MAGIC).unwrap();
            f.write_all(&16u32.to_le_bytes()).unwrap(); // claims 16-byte key
            f.write_all(&512u32.to_le_bytes()).unwrap(); // claims 512-byte payload
            f.write_all(&256u32.to_le_bytes()).unwrap(); // claims 256-byte compressed
            f.write_all(&0x1234_5678u32.to_le_bytes()).unwrap();
            f.write_all(&FLAG_ZSTD.to_le_bytes()).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.write_all(b"partial-key").unwrap(); // truncated mid-record!
            f.flush().unwrap();
        }

        // Reopen: both k1 and k2 must still load cleanly; truncated tail ignored.
        let recovered = PackStore::open(&tmp.0).unwrap();
        assert_eq!(recovered.get(k1), PackRead::Hit(p1.clone()));
        assert_eq!(recovered.get(k2), PackRead::Hit(p2.clone()));

        // Appending k3 cleanly overwrites the dead partial tail.
        let k3 = "0c00000000000003";
        let p3 = b"third-payload-after-crash-recovery-repeated-repeated".to_vec();
        recovered.put(k3, &p3).unwrap();
        let reopened2 = PackStore::open(&tmp.0).unwrap();
        assert_eq!(reopened2.get(k1), PackRead::Hit(p1.clone()));
        assert_eq!(reopened2.get(k2), PackRead::Hit(p2.clone()));
        assert_eq!(reopened2.get(k3), PackRead::Hit(p3.clone()));

        // 2. Flip a bit inside the last byte of k3's payload on disk.
        let mut raw = std::fs::read(&shard_path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        std::fs::write(&shard_path, &raw).unwrap();

        let after_flip = PackStore::open(&tmp.0).unwrap();
        assert_eq!(after_flip.get(k1), PackRead::Hit(p1));
        assert_eq!(after_flip.get(k2), PackRead::Hit(p2));
        assert_eq!(after_flip.get(k3), PackRead::Corrupt);
    }

    #[test]
    fn multithreaded_concurrent_read_write_stress_across_shards() {
        let tmp = TempDir::new("stress");
        let store = Arc::new(PackStore::open(&tmp.0).unwrap());
        let threads = 8usize;
        let items_per_thread = 24usize;
        let barrier = Arc::new(Barrier::new(threads));

        std::thread::scope(|s| {
            for t in 0..threads {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                s.spawn(move || {
                    barrier.wait();
                    for i in 0..items_per_thread {
                        let shard_hex = (t + i) % 16;
                        let key = format!("{shard_hex:x}t{t:02}i{i:03}");
                        let mut payload = Vec::with_capacity(2048);
                        for j in 0..64u32 {
                            payload.extend_from_slice(&(t as u32).to_le_bytes());
                            payload.extend_from_slice(&(i as u32).to_le_bytes());
                            payload.extend_from_slice(&j.to_le_bytes());
                            payload.extend_from_slice(&[0xA5; 20]);
                        }
                        store.put(&key, &payload).unwrap();
                        assert_eq!(store.get(&key), PackRead::Hit(payload));
                    }
                });
            }
        });

        let reopened = PackStore::open(&tmp.0).unwrap();
        for t in 0..threads {
            for i in 0..items_per_thread {
                let shard_hex = (t + i) % 16;
                let key = format!("{shard_hex:x}t{t:02}i{i:03}");
                assert!(reopened.contains(&key));
                assert!(matches!(reopened.get(&key), PackRead::Hit(_)));
            }
        }
    }

    #[test]
    fn sidecar_index_recovers_from_missing_truncated_corrupt_and_lagging_amri() {
        let tmp = TempDir::new("sidecar");
        let store = PackStore::open(&tmp.0).unwrap();

        let k1 = "0100000000000001";
        let k2 = "0200000000000002";
        let k3 = "0300000000000003";
        let p1 = b"sidecar-payload-one-repeated-repeated-repeated-repeated".to_vec();
        let p2 = b"sidecar-payload-two-repeated-repeated-repeated-repeated".to_vec();
        let p3 = b"sidecar-payload-three-repeated-repeated-repeated-repeated".to_vec();
        store.put(k1, &p1).unwrap();
        store.put(k2, &p2).unwrap();

        let shard = shard_for_key(k1);
        let idx_path = tmp.0.join(format!("pack-{shard}.amri"));
        assert!(idx_path.is_file(), "sidecar .amri must be created on put");

        // 1. Delete .amri -> reopen must rebuild .amri via scan_records and serve all keys.
        std::fs::remove_file(&idx_path).unwrap();
        let rebuilt = PackStore::open(&tmp.0).unwrap();
        assert!(idx_path.is_file(), "reopen must rebuild missing .amri");
        assert_eq!(rebuilt.get(k1), PackRead::Hit(p1.clone()));
        assert_eq!(rebuilt.get(k2), PackRead::Hit(p2.clone()));

        // 2. Simulate crash after writing k3 to .amrp before updating .amri (truncate .amri back).
        let idx_before_k3 = std::fs::read(&idx_path).unwrap();
        rebuilt.put(k3, &p3).unwrap();
        std::fs::write(&idx_path, &idx_before_k3).unwrap();
        // Append trailing garbage bytes to .amri as well.
        {
            let mut f = OpenOptions::new().append(true).open(&idx_path).unwrap();
            f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x11]).unwrap();
        }
        let caught_up = PackStore::open(&tmp.0).unwrap();
        assert_eq!(caught_up.get(k1), PackRead::Hit(p1.clone()));
        assert_eq!(caught_up.get(k2), PackRead::Hit(p2.clone()));
        assert_eq!(caught_up.get(k3), PackRead::Hit(p3.clone()));

        // 3. Reopen again: repaired .amri must load cleanly with zero errors.
        let warm = PackStore::open(&tmp.0).unwrap();
        assert_eq!(warm.get(k1), PackRead::Hit(p1));
        assert_eq!(warm.get(k2), PackRead::Hit(p2));
        assert_eq!(warm.get(k3), PackRead::Hit(p3));
    }
}
