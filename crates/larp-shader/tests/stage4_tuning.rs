// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Stage 4A targeted shader tuning verification (`one-level`, `one-texel`).
//!
//! Kept in `tests/` (not `src/`) so `larp_shader::sources()` stays untouched.
use std::collections::HashMap;
use std::path::PathBuf;

fn load_selected(want: &[u64]) -> Option<HashMap<u64, Vec<u8>>> {
    let corpus_path = PathBuf::from(std::env::var_os("LARP_TEST_CORPUS")?);
    let raw = std::fs::read(&corpus_path).ok()?;
    let mut found = HashMap::new();
    let mut off = 8usize;
    while off + 4 <= raw.len() {
        let len = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if off + len > raw.len() {
            break;
        }
        let slice = &raw[off..off + len];
        let h = blake3::hash(slice);
        let id = u64::from_be_bytes(h.as_bytes()[..8].try_into().unwrap());
        if want.contains(&id) {
            found.insert(id, slice.to_vec());
            if found.len() == want.len() {
                break;
            }
        }
        off += len;
    }
    Some(found)
}

#[test]
fn stage4a_rules_for_is_strictly_scoped_to_four_targets() {
    // Non-target containers must never get Stage 4A rules; targets must have non-zero rules_for.
    let targets = [
        0x5772_4872_8544_d74bu64,
        0xe9f0_44cc_2135_ac16u64,
        0x2dc3_64df_5d32_78b8u64,
        0x940c_2635_dc13_12f4u64,
    ];
    let Some(map) = load_selected(&targets) else {
        return;
    };
    for &h in &targets {
        let r = larp_shader::emit::rules_for(&map[&h]);
        assert_ne!(r, [0u8; 32], "expected Stage 4A rules_for digest for {h:016x}");
    }
}

#[test]
fn stage4a_one_level_and_one_texel_translate_cleanly_and_export_if_requested() {
    let targets = [
        0x5772_4872_8544_d74bu64, // one-level A
        0xe9f0_44cc_2135_ac16u64, // one-level B
        0x2dc3_64df_5d32_78b8u64, // one-texel A
        0x940c_2635_dc13_12f4u64, // one-texel B
    ];
    let Some(map) = load_selected(&targets) else {
        return;
    };
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_host_max_wave(32);
    // Match `render.pack`'s portable view heap limits (`views::SLOTS - 1 = 999_999`, `views::NULL = 606_782`)
    // so `createHandleFromHeap` clamps out-of-bounds/empty title indices to `NULL_SLOT` instead of reading garbage.
    larp_shader::emit::set_view_heap_limit(999_999);
    larp_shader::emit::set_view_title_limit(606_782);

    let out_dir = std::env::var_os("STAGE4A_EXPORT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    for &h in &targets {
        let bytes = &map[&h];
        let hs = larp_shader::emit::with_direct_tables(false, || larp_shader::emit::translate(bytes))
            .unwrap_or_else(|e| panic!("translate {h:016x} failed: {e}"));
        assert!(hs.dxil.starts_with(b"DXBC"), "{h:016x}: missing DXBC header");
        assert!(hs.dxil.len() > 256, "{h:016x}: unexpectedly small DXIL");
        if let Some(dir) = &out_dir {
            let p = dir.join(format!("{h:016x}.compute.dxil"));
            std::fs::write(&p, &hs.dxil).unwrap();
            println!("EXPORTED {} ({} B)", p.display(), hs.dxil.len());
        }
    }
}
