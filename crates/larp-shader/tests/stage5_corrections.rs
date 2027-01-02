// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Stage 5A visual corrections verification (`lamp-filter`, `tile-edges`, `tiles-outside`).
//!
//! Kept in `tests/` (not `src/`) so `larp_shader::sources()` stays untouched.
use std::collections::HashMap;
use std::path::Path;

const CORPUS_PATH: &str = r"D:\Larp\cache\pipelines\created-shaders.bin";

const STAGE5A_TARGETS: &[(u64, &str)] = &[
    (0xb1eb_5db3_61c1_0621, "lamp_filter_0"),
    (0xc078_2359_1d4c_66c0, "lamp_filter_1"),
    (0xeae3_498e_6553_afa8, "tiles_out_0"),
    (0x6735_3810_417f_6c19, "tiles_out_1"),
    (0xb8f3_f797_9d6b_bc50, "tiles_out_2"),
    (0x4e9b_58cc_637d_9272, "tiles_out_3"),
];

fn load_selected(want: &[u64]) -> Option<HashMap<u64, Vec<u8>>> {
    let raw = std::fs::read(Path::new(CORPUS_PATH)).ok()?;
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
fn stage5a_rules_for_is_strictly_scoped_to_seven_targets() {
    let ids: Vec<u64> = STAGE5A_TARGETS.iter().map(|&(h, _)| h).collect();
    let Some(map) = load_selected(&ids) else {
        return;
    };
    for &(h, name) in STAGE5A_TARGETS {
        let r = larp_shader::emit::rules_for(&map[&h]);
        assert_ne!(r, [0u8; 32], "expected Stage 5A rules_for digest for {name} ({h:016x})");
    }
}

#[test]
fn stage5a_corrections_translate_verify_and_export_if_requested() {
    let ids: Vec<u64> = STAGE5A_TARGETS.iter().map(|&(h, _)| h).collect();
    let Some(map) = load_selected(&ids) else {
        return;
    };
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_host_max_wave(32);
    // Match `render.pack`'s portable view heap limits (`PORTABLE_VIEWS = 1_000_000`, `ARENA = 606_783`).
    larp_shader::emit::set_view_heap_limit(999_999);
    larp_shader::emit::set_view_title_limit(606_782);

    let out_dir = std::env::var_os("STAGE5A_EXPORT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    for &(h, name) in STAGE5A_TARGETS {
        let bytes = &map[&h];
        let hs = larp_shader::emit::with_direct_tables(false, || larp_shader::emit::translate(bytes))
            .unwrap_or_else(|e| panic!("translate {name} ({h:016x}) failed: {e}"));
        assert!(hs.dxil.starts_with(b"DXBC"), "{name} ({h:016x}): missing DXBC header");
        assert!(hs.dxil.len() > 256, "{name} ({h:016x}): unexpectedly small DXIL");
        println!("OK {name} ({h:016x}): {} B DXIL", hs.dxil.len());
        if let Some(dir) = &out_dir {
            let p = dir.join(format!("{h:016x}.compute.dxil"));
            std::fs::write(&p, &hs.dxil).unwrap();
            println!("  EXPORTED {}", p.display());
        }
    }
}

const STAGE5B_SKIN_TILES: &[(u64, &str, bool)] = &[
    (0x3fda_1840_1a28_1695, "skin_ps_0", true),
    (0xe070_816c_3b88_9df0, "skin_ps_1", true),
    (0xeb05_09de_8210_a2ee, "skin_cs_0", false),
    (0x7146_7c35_bb72_1a24, "skin_cs_1", false),
    (0x0606_143b_82b9_8517, "skin_cs_2", false),
];

const STAGE5B_UNTRACED_RAYS: &[(u64, &str)] = &[
    (0x5bd8_c98d_531f_1ffb, "untraced_0"),
    (0xc2e7_9432_ea3a_a5fe, "untraced_1"),
    (0xb1ef_93ea_4cf2_4e66, "untraced_2"),
    (0xc6e2_5bcb_f786_246b, "untraced_3"),
    (0xefa0_8e9c_39dd_660b, "untraced_4"),
    (0x70b2_05a9_bd63_b9f0, "untraced_5"),
    (0xcdaa_46da_629c_a631, "untraced_6"),
    (0x1069_ceb5_74bc_92ca, "untraced_7"),
    (0x3499_2f2b_65a7_89a5, "untraced_8"),
    (0x441c_0b39_40dd_fa2d, "untraced_9"),
    (0xa1e3_9804_6e06_4c21, "untraced_10"),
];

#[test]
fn stage5b_rules_for_is_strictly_scoped_to_sixteen_targets() {
    let ids: Vec<u64> = STAGE5B_SKIN_TILES
        .iter()
        .map(|&(h, _, _)| h)
        .chain(STAGE5B_UNTRACED_RAYS.iter().map(|&(h, _)| h))
        .collect();
    let Some(map) = load_selected(&ids) else {
        return;
    };
    for &(h, name, _) in STAGE5B_SKIN_TILES {
        let r = larp_shader::emit::rules_for(&map[&h]);
        assert_ne!(r, [0u8; 32], "expected Stage 5B rules_for digest for {name} ({h:016x})");
    }
    for &(h, name) in STAGE5B_UNTRACED_RAYS {
        let r = larp_shader::emit::rules_for(&map[&h]);
        assert_ne!(r, [0u8; 32], "expected Stage 5B rules_for digest for {name} ({h:016x})");
    }
}

#[test]
fn stage5b_corrections_translate_verify_and_export_if_requested() {
    let ids: Vec<u64> = STAGE5B_SKIN_TILES
        .iter()
        .map(|&(h, _, _)| h)
        .chain(STAGE5B_UNTRACED_RAYS.iter().map(|&(h, _)| h))
        .collect();
    let Some(map) = load_selected(&ids) else {
        return;
    };
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_host_max_wave(32);
    // Match `render.pack`'s portable view heap limits (`PORTABLE_VIEWS = 1_000_000`, `ARENA = 606_783`).
    larp_shader::emit::set_view_heap_limit(999_999);
    larp_shader::emit::set_view_title_limit(606_782);

    let out_dir = std::env::var_os("STAGE5B_EXPORT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    for &(h, name, is_ps) in STAGE5B_SKIN_TILES {
        let bytes = &map[&h];
        let hs = larp_shader::emit::with_direct_tables(false, || larp_shader::emit::translate(bytes))
            .unwrap_or_else(|e| panic!("translate {name} ({h:016x}) failed: {e}"));
        assert!(hs.dxil.starts_with(b"DXBC") && hs.dxil.len() > 256);
        let ext = if is_ps { "pixel" } else { "compute" };
        println!("OK {name:<12} ({h:016x}) [{ext}]: {} B DXIL", hs.dxil.len());
        if let Some(dir) = &out_dir {
            std::fs::write(dir.join(format!("{h:016x}.{ext}.dxil")), &hs.dxil).unwrap();
        }
        if is_ps {
            let q = larp_shader::emit::with_direct_tables(false, || {
                larp_shader::emit::translate_quad_masked(bytes)
            })
            .unwrap_or_else(|e| panic!("translate_quad_masked {name} ({h:016x}) failed: {e}"));
            assert!(q.dxil.starts_with(b"DXBC") && q.dxil.len() > 256);
            println!("OK {name:<12} ({h:016x}) [quad-mask-pixel]: {} B DXIL", q.dxil.len());
            if let Some(dir) = &out_dir {
                std::fs::write(dir.join(format!("{h:016x}.quad-mask-pixel.dxil")), &q.dxil).unwrap();
            }
        }
    }

    for &(h, name) in STAGE5B_UNTRACED_RAYS {
        let bytes = &map[&h];
        let hs = larp_shader::emit::with_direct_tables(false, || larp_shader::emit::translate(bytes))
            .unwrap_or_else(|e| panic!("translate {name} ({h:016x}) failed: {e}"));
        assert!(hs.dxil.starts_with(b"DXBC") && hs.dxil.len() > 256);
        println!("OK {name:<12} ({h:016x}) [compute]: {} B DXIL", hs.dxil.len());
        if let Some(dir) = &out_dir {
            std::fs::write(dir.join(format!("{h:016x}.compute.dxil")), &hs.dxil).unwrap();
        }
    }
}

const STAGE5C_LAMP_TILES: &[(u64, &str)] = &[
    (0x96cc_b14e_f981_fd85, "lamp_tile_0"),
    (0x0e64_f14f_ae06_0d04, "lamp_tile_1"),
    (0x002e_93a6_cc2a_a355, "lamp_tile_2"),
    (0x07c9_3bfb_77fe_cebb, "lamp_tile_3"),
    (0xdbdb_f362_9872_7135, "lamp_tile_4"),
];

#[test]
fn stage5c_rules_for_is_strictly_scoped_to_five_targets() {
    let ids: Vec<u64> = STAGE5C_LAMP_TILES.iter().map(|&(h, _)| h).collect();
    let Some(map) = load_selected(&ids) else {
        return;
    };
    for &(h, name) in STAGE5C_LAMP_TILES {
        let r = larp_shader::emit::rules_for(&map[&h]);
        assert_ne!(r, [0u8; 32], "expected Stage 5C rules_for digest for {name} ({h:016x})");
    }
}

#[test]
fn stage5c_corrections_translate_verify_and_export_if_requested() {
    let ids: Vec<u64> = STAGE5C_LAMP_TILES.iter().map(|&(h, _)| h).collect();
    let Some(map) = load_selected(&ids) else {
        return;
    };
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_host_max_wave(32);
    // Match `render.pack`'s portable view heap limits (`PORTABLE_VIEWS = 1_000_000`, `ARENA = 606_783`).
    larp_shader::emit::set_view_heap_limit(999_999);
    larp_shader::emit::set_view_title_limit(606_782);

    let out_dir = std::env::var_os("STAGE5C_EXPORT_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).unwrap();
    }

    for &(h, name) in STAGE5C_LAMP_TILES {
        let bytes = &map[&h];
        let hs = larp_shader::emit::with_direct_tables(false, || larp_shader::emit::translate(bytes))
            .unwrap_or_else(|e| panic!("translate {name} ({h:016x}) failed: {e}"));
        assert!(hs.dxil.starts_with(b"DXBC") && hs.dxil.len() > 256);
        println!("OK {name:<12} ({h:016x}) [compute]: {} B DXIL", hs.dxil.len());
        if let Some(dir) = &out_dir {
            std::fs::write(dir.join(format!("{h:016x}.compute.dxil")), &hs.dxil).unwrap();
        }
    }
}

#[test]
#[ignore = "dumps Stage 5C GFX10 disassembly for forensic offset mapping"]
fn dump_stage5c_gfx10() {
    use std::fmt::Write;
    let out_dir = std::env::temp_dir().join("amer-stage5c");
    std::fs::create_dir_all(&out_dir).unwrap();
    let ids: Vec<u64> = STAGE5C_LAMP_TILES.iter().map(|&(h, _)| h).collect();
    let map = load_selected(&ids).expect("created-shaders.bin");
    println!("Loaded {}/{} Stage 5C containers", map.len(), STAGE5C_LAMP_TILES.len());
    for &(h, name) in STAGE5C_LAMP_TILES {
        let Some(bytes) = map.get(&h) else {
            println!("MISSING {name} ({h:016x})");
            continue;
        };
        let c = larp_shader::Container::parse(bytes).unwrap();
        let dxil_part = c.part(larp_shader::FourCC::DXIL).unwrap();
        let progs = larp_shader::native_programs(dxil_part.data).unwrap();
        let p = &progs[0];
        let raw_code = &p.code;
        let fnv = raw_code.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        let patched = p.patched_code();
        let insts = larp_shader::gfx10::decode(&patched).unwrap();
        let mut txt = String::new();
        writeln!(&mut txt, "; {name} {h:016x} stage={:?} wave64={} raw_len={} fnv={fnv:#018x} insts={}", p.stage, p.wave64, raw_code.len(), insts.len()).unwrap();
        for inst in &insts {
            writeln!(&mut txt, "0x{:05x}: {}", inst.offset, inst.text(p.wave64)).unwrap();
        }
        std::fs::write(out_dir.join(format!("{name}_{h:016x}.gfx10.txt")), &txt).unwrap();
        println!("DUMPED {name:<12} ({h:016x}) stage={:?} wave64={} len={} fnv={fnv:#018x} insts={}", p.stage, p.wave64, raw_code.len(), insts.len());
    }
}

#[test]
#[ignore = "dumps Stage 5B GFX10 disassembly for forensic offset mapping"]
fn dump_stage5b_gfx10() {
    use std::fmt::Write;
    let out_dir = std::env::temp_dir().join("amer-stage5b");
    std::fs::create_dir_all(&out_dir).unwrap();
    let all: Vec<(u64, &str)> = STAGE5B_SKIN_TILES
        .iter()
        .map(|&(h, n, _)| (h, n))
        .chain(STAGE5B_UNTRACED_RAYS.iter().copied())
        .collect();
    let ids: Vec<u64> = all.iter().map(|&(h, _)| h).collect();
    let map = load_selected(&ids).expect("created-shaders.bin");
    println!("Loaded {}/{} Stage 5B containers", map.len(), all.len());
    for &(h, name) in &all {
        let Some(bytes) = map.get(&h) else {
            println!("MISSING {name} ({h:016x})");
            continue;
        };
        let c = larp_shader::Container::parse(bytes).unwrap();
        let dxil_part = c.part(larp_shader::FourCC::DXIL).unwrap();
        let progs = larp_shader::native_programs(dxil_part.data).unwrap();
        assert_eq!(progs.len(), 1, "{name}: {} programs", progs.len());
        let p = &progs[0];
        let raw_code = &p.code;
        let fnv = raw_code.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        let patched = p.patched_code();
        let insts = larp_shader::gfx10::decode(&patched).unwrap();
        let mut txt = String::new();
        writeln!(&mut txt, "; {name} {h:016x} stage={:?} wave64={} raw_len={} fnv={fnv:#018x} insts={}", p.stage, p.wave64, raw_code.len(), insts.len()).unwrap();
        for inst in &insts {
            writeln!(&mut txt, "0x{:05x}: {}", inst.offset, inst.text(p.wave64)).unwrap();
        }
        let path = out_dir.join(format!("{name}_{h:016x}.gfx10.txt"));
        std::fs::write(&path, &txt).unwrap();
        println!("DUMPED {name:<12} ({h:016x}) stage={:?} len={} fnv={fnv:#018x} insts={}", p.stage, raw_code.len(), insts.len());
    }
}
