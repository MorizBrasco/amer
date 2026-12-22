// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use larp_pipeline::{Cache, CacheKey, Converter};
use larp_shader::emit::HostShader;
#[cfg(test)]
use larp_shader::HwStage;

use crate::packfile::{PackRead, PackStore, pack_enabled};
use crate::shader_cache_codec::{decode, encode};

static CACHE: OnceLock<Cache> = OnceLock::new();
static PACK: OnceLock<Arc<PackStore>> = OnceLock::new();
static CONTAINER_PACK: OnceLock<Arc<PackStore>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(&dir) {
        Ok(cache) => {
            if pack_enabled() {
                match PackStore::open(&dir) {
                    Ok(pack) => {
                        let _ = PACK.set(Arc::new(pack));
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        "shader cache: packfile store could not be opened, using loose entries"
                    ),
                }
                let containers_dir = dir.join("containers");
                match PackStore::open(&containers_dir) {
                    Ok(pack) => {
                        let _ = CONTAINER_PACK.set(Arc::new(pack));
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        "shader cache: container packfile store could not be opened, containers remain pinned in RAM"
                    ),
                }
            }
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Persists a raw console shader container by its full 64-char BLAKE3 hex key
/// into the sharded container packfile store so heap RAM can be shed safely.
pub(crate) fn persist_container(full_hex: &str, bytes: &[u8]) -> bool {
    let Some(pack) = CONTAINER_PACK.get() else {
        return false;
    };
    pack.put_if_absent(full_hex, bytes).unwrap_or(false)
}

/// Reloads a previously shed console shader container by its full 64-char
/// BLAKE3 hex key from the sharded container packfile store.
pub(crate) fn load_container(full_hex: &str) -> Option<Vec<u8>> {
    let pack = CONTAINER_PACK.get()?;
    match pack.get(full_hex) {
        PackRead::Hit(bytes) => Some(bytes),
        PackRead::Miss | PackRead::Corrupt => None,
    }
}

/// Fast O(1)/stat persistence check for a translated shader entry without
/// reading or decoding its DXIL bytes from disk.
pub(crate) fn is_persisted(container: &[u8], id: &'static str, extra: &[u8]) -> bool {
    crate::nvapi::qualify_rt_positions();
    let Some(cache) = CACHE.get() else {
        return false;
    };
    let build_digest = build();
    let wave32 = larp_shader::emit::host_uses_wave32();
    let diagnostics = larp_shader::emit::differs_by_diagnostics(container);
    let rules = larp_shader::emit::rules_for(container);
    let input = [
        &build_digest[..],
        &[u8::from(wave32)],
        &[u8::from(diagnostics)],
        &rules[..],
        extra,
        container,
    ]
    .concat();
    struct KeyOnly(&'static str);
    impl Converter for KeyOnly {
        fn id(&self) -> &'static str {
            self.0
        }
        fn version(&self) -> u32 {
            3
        }
        fn convert(&self, _input: &[u8]) -> anyhow::Result<Vec<u8>> {
            unreachable!("KeyOnly only computes cache keys")
        }
    }
    let key = CacheKey::new(&KeyOnly(id), &input);
    if let Some(pack) = PACK.get()
        && pack.contains(&key.to_hex())
    {
        return true;
    }
    cache.path_for(&key).is_file()
}

/// This translator's key ([`build`]) as hex: what `larp precompile` filled the
/// shader cache for.
pub(crate) fn key_hex() -> String {
    blake3::Hash::from_bytes(*build()).to_hex().to_string()
}

/// Translates `container` into the on-disk shader cache without keeping it in
/// the pipeline table (used by `larp precompile`); whether it translated.
pub(crate) fn translate_into_cache(container: &[u8]) -> bool {
    crate::descriptor::host::probe_view_limit();
    host_shader(container).is_ok()
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`larp_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of `shader_cache_codec.rs` (the
/// entries' wire-format encoding), and of the translation settings it runs with
/// (the loop limit, the view heap's null slot and the end of the title's slots
/// there, the clean-up passes, and every `LARP_` switch a translation reads,
/// `larp_shader::SWITCHES`).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        for source in larp_shader::sources().iter().copied().chain([include_str!("shader_cache_codec.rs")]) {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then) or native SM 6.2 16-bit floats: known once the host is made, as it is now.
        hash.update(&[u8::from(larp_shader::emit::host_uses_wave32())]);
        hash.update(&larp_shader::emit::host_float_bits().to_le_bytes());
        // And whether the host is NVIDIA's, whose graphics stages read user
        // data at rows the driver cannot know (`larp_shader::emit::USER_ZERO`),
        // and whether RayQuery `Committed*` getters are guarded (AMD/Intel or env).
        hash.update(&[u8::from(larp_shader::emit::host_nvidia())]);
        hash.update(&[u8::from(larp_shader::emit::committed_guard())]);
        hash.update(&[u8::from(larp_shader::emit::host_uses_native_f16())]);
        crate::nvapi::qualify_rt_positions();
        hash.update(&[u8::from(larp_shader::emit::sites::missed())]);
        hash.update(&[u8::from(larp_shader::emit::sites::nvapi_op98())]);
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        for name in larp_shader::SWITCHES {
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The translation of a console shader container with every table constant
/// view read through the lists (`larp_shader::emit::translate_with_lists`),
/// for a program with a replacement (`crate::shader_replace`), whose code
/// reads them so: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_with_lists(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_with_lists(c).map_err(|e| e.to_string());
    translation(container, "shader-lists.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

/// PSO-specialized pixel shader pruned to `live_rt_mask` (4 bits per RT `0..8`).
pub(crate) fn host_shader_ps_pruned(
    container: &[u8],
    live_rt_mask: u32,
    lists: bool,
) -> Result<HostShader, String> {
    let mut extra = [0u8; 5];
    extra[..4].copy_from_slice(&live_rt_mask.to_le_bytes());
    extra[4] = u8::from(lists);
    let translate = move |c: &[u8]| {
        larp_shader::emit::translate_ps_pruned(c, live_rt_mask, lists).map_err(|e| e.to_string())
    };
    translation_extra(container, "shader-ps-pruned.dxil", &extra, translate)
}

/// PSO-specialized mesh/vertex shader pruned to `live_rows` (`(row, read_abs_mask)`
/// for every `kind == 0` row declared in the paired PS `ISG1`, or empty for depth-only).
pub(crate) fn host_shader_geo_pruned(
    container: &[u8],
    live_rows: &[(u32, u8)],
    lists: bool,
) -> Result<HostShader, String> {
    let mut extra = Vec::with_capacity(5 + live_rows.len() * 5);
    extra.push(u8::from(lists));
    extra.extend((live_rows.len() as u32).to_le_bytes());
    for &(row, mask) in live_rows {
        extra.extend(row.to_le_bytes());
        extra.push(mask);
    }
    let rows = live_rows.to_vec();
    let translate = move |c: &[u8]| {
        larp_shader::emit::translate_geo_pruned(c, &rows, lists).map_err(|e| e.to_string())
    };
    translation_extra(container, "shader-geo-pruned.dxil", &extra, translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    translation_extra(container, id, &[], translate)
}

fn translation_extra(
    container: &[u8],
    id: &'static str,
    extra: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    crate::nvapi::qualify_rt_positions();
    match CACHE.get() {
        Some(cache) => cached_extra_with_pack(
            cache,
            PACK.get().map(Arc::as_ref),
            id,
            build(),
            larp_shader::emit::host_uses_wave32(),
            larp_shader::emit::differs_by_diagnostics(container),
            &larp_shader::emit::rules_for(container),
            extra,
            container,
            translate,
        ),
        None => translate(container),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules, optional specialization key, and container in (`prefix_len` bytes before
/// the container), the encoded translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its specialized variant.
    id: &'static str,
    prefix_len: usize,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts; 2 had no
        // `direct_constants`.
        3
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[self.prefix_len..]).map_err(anyhow::Error::msg)?;
        let _zone = larp_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`larp_shader::emit::rules_for`).
#[cfg_attr(not(test), allow(dead_code))]
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_extra(cache, id, build, wave32, diagnostics, rules, &[], container, translate)
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
fn cached_extra(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    extra: &[u8],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_extra_with_pack(cache, None, id, build, wave32, diagnostics, rules, extra, container, translate)
}

#[allow(clippy::too_many_arguments)]
fn cached_extra_with_pack(
    cache: &Cache,
    pack: Option<&PackStore>,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    extra: &[u8],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let prefix_len = KEYED + extra.len();
    let input = [
        &build[..],
        &[u8::from(wave32)],
        &[u8::from(diagnostics)],
        &rules[..],
        extra,
        container,
    ]
    .concat();
    debug_assert_eq!(input.len(), prefix_len + container.len());
    let converter = Translate {
        id,
        prefix_len,
        translate,
        ran: AtomicBool::new(false),
    };

    if let Some(pack) = pack {
        let key = CacheKey::new(&converter, &input);
        let key_hex = key.to_hex();

        // 1. Check sharded zstd-1 + CRC32 packfile first.
        match pack.get(&key_hex) {
            PackRead::Hit(bytes) => {
                if let Some(shader) = decode(&bytes) {
                    HITS.fetch_add(1, Ordering::Relaxed);
                    tracing::trace!(key = %key_hex, "shader cache: from packfile");
                    return Ok(shader);
                }
                tracing::debug!(key = %key_hex, "shader cache: packfile entry undecodable, checking loose cache");
            }
            PackRead::Corrupt => {
                tracing::debug!(key = %key_hex, "shader cache: packfile CRC/framing mismatch, checking loose cache");
            }
            PackRead::Miss => {}
        }

        // 2. Seamlessly fall back to existing legacy loose file (never deleted or overwritten).
        let loose_path = cache.path_for(&key);
        if loose_path.is_file() {
            let read = {
                let _zone = larp_tracy::zone!("shader cache: read");
                std::fs::read(&loose_path).ok().and_then(|b| decode(&b))
            };
            if let Some(shader) = read {
                HITS.fetch_add(1, Ordering::Relaxed);
                tracing::trace!(path = %loose_path.display(), "shader cache: from legacy loose cache");
                return Ok(shader);
            }
        }

        // 3. Cache miss: translate and append to sharded packfile.
        let shader = (converter.translate)(container)?;
        let encoded = {
            let _zone = larp_tracy::zone!("shader cache: encode");
            encode(&shader)
        };
        if pack.put(&key_hex, &encoded).is_ok() {
            MISSES.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(key = %key_hex, "shader cache: translated and packed");
            return Ok(shader);
        }
        // Pack write failed: fall through to legacy loose file cache.
    }

    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = larp_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

#[cfg(test)]
#[path = "../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-scoped-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let got = cached(&cache, "shader.dxil", &build_digest, true, false, &rules[i], c, |_| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok(stub(tag))
            })
            .expect("cached lookup");
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        misses.load(Ordering::Relaxed)
    };

    // Cold pass: all 4 entries miss.
    assert_eq!(run_pass(&base_rules), 4);
    // Warm pass: all 4 hit on disk.
    assert_eq!(run_pass(&base_rules), 0);

    // Independent change in each scoped bucket invalidates only that 1 entry; 3 remain warm.
    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        // Immediate replay with the mutated rules is 100% warm again.
        assert_eq!(run_pass(&mutated), 0);
    }

    // Aux-only edit leaves both `build_digest` and `rules` unchanged: 0 misses.
    assert_eq!(run_pass(&base_rules), 0);
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}

#[cfg(test)]
#[test]
fn packfile_shader_cache_roundtrip_and_loose_fallback() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("amer-shader-pack-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag, 0x11, 0x22, 0x33],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
        }
    };

    let build_digest = [0xBBu8; 32];
    let rules = [0x11u8; 32];

    // 1. Seed a legacy loose file (simulating v5.2.8.1 cache).
    let legacy_container = b"legacy-loose-shader-v5281";
    let legacy_res = cached(&cache, "shader.dxil", &build_digest, true, false, &rules, legacy_container, |_| {
        Ok(stub(0xA1))
    })
    .unwrap();
    assert_eq!(legacy_res.dxil[4], 0xA1);

    // 2. Open PackStore alongside legacy loose cache: legacy entry hits without translating.
    let pack = PackStore::open(&dir).expect("open packfile store");
    let misses = AtomicUsize::new(0);
    let from_loose = cached_extra_with_pack(
        &cache,
        Some(&pack),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        &[],
        legacy_container,
        |_| {
            misses.fetch_add(1, Ordering::Relaxed);
            Ok(stub(0xFF))
        },
    )
    .unwrap();
    assert_eq!(misses.load(Ordering::Relaxed), 0);
    assert_eq!(from_loose.dxil[4], 0xA1);

    // 3. New entry is written to packfile (not loose) and hits after reopen.
    let new_container = b"new-packed-shader-gate23";
    let packed = cached_extra_with_pack(
        &cache,
        Some(&pack),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        &[],
        new_container,
        |_| {
            misses.fetch_add(1, Ordering::Relaxed);
            Ok(stub(0xB2))
        },
    )
    .unwrap();
    assert_eq!(misses.load(Ordering::Relaxed), 1);
    assert_eq!(packed.dxil[4], 0xB2);

    let reopened = PackStore::open(&dir).expect("reopen packfile store");
    let warm = cached_extra_with_pack(
        &cache,
        Some(&reopened),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        &[],
        new_container,
        |_| {
            misses.fetch_add(1, Ordering::Relaxed);
            Ok(stub(0xEE))
        },
    )
    .unwrap();
    assert_eq!(misses.load(Ordering::Relaxed), 1);
    assert_eq!(warm.dxil[4], 0xB2);

    std::fs::remove_dir_all(dir).expect("remove test pack cache");
}
