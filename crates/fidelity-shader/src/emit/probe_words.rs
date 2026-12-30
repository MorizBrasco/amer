//! GI probe words past probe 65,535.
//!
//! The title lists the rays of its screen probes (GI) as one dword each: the probe's number
//! in the low 16 bits and the ray's number within the probe (0-127) in the high 16
//! (`CS_ScreenProbes_GenerateRayBins` and `CS_ScreenProbes_GenerateShaderBins`,
//! `v_lshl_or_b32 word, ray, 16, probe`). A reader takes the word apart with
//! `v_lshrrev_b32 hi, 16, word` and `v_and_b32 lo, 0xffff, word`, and finds the ray's slot as
//! `(lo << 7) + hi` (`v_lshl_add_u32 .., lo, 7, hi`): the four traces that bin their rays,
//! `CS_ScreenProbe_RayMiss`, and every `CS_RaytracingResolve` (one for each material) and
//! `CS_DummyResolve`, which take the same unpacking for the words of their other passes:
//! the reflections' pixel, `x | y << 16`, and the primary rays' and irradiance cache's. In a
//! player's saved shaders of the title: 346 programs, one unpacking each.
//!
//! GI Ultra puts a probe on every 8 x 8 pixels (`by_hash::GI_ULTRA_PROBES`). At a render of
//! 3440 x 1440 that is 430 x 180 = 77,400 probes, more than 16 bits number: probe 65,536 and
//! after were read as probe 0 and after, with their bit 16 in the ray's number, their rays
//! landed in the first probes' slots, and the last 11,864 probes (the bottom 28 rows) were
//! never lit (a dark band across the bottom of the screen at DLSS's native mode and DLAA). The console's GI stops at 16 x 16 pixels, and the title's
//! renders at the sizes it was made for keep under 65,536 probes there.
//!
//! The two writers (`by_hash::PROBE_WORD_WRITERS`) write a probe past 65,535 in another form,
//! with bit 31 set as its mark: the probe in bits 0-19, the ray in bits 20-26, bits 27-30
//! clear. Every other word is as the title writes it. The readers' unpacking becomes
//!
//! ```text
//! s  = 16 + 4 * (word >> 31)
//! lo = word & ((1 << s) - 1)
//! hi = (word & 0x7fffffff) >> s
//! ```
//!
//! which gives what the title's does for a word without the mark (none of the title's words has
//! bit 31 set: the largest high half any pass writes is a pixel's row), and the probe and the
//! ray for a marked one. Twenty bits number 1,048,576 probes (8K at 8 pixels is 518,400), and
//! `(lo << 7) + hi` stays below 2^27.
//!
//! The unpacking takes 12 bytes, the new one 32: it moves to a stretch behind the program's
//! end, reached by `s_branch` from its place and leading back by another (`by_hash::CODE`'s
//! stretches do the same). The stretch writes the two registers the title's pair writes, and
//! one more that no instruction of the program names, above the program's own where there is
//! one ([`Plan::scratch`]); it reads and writes neither SCC nor VCC. The rule goes by the shape of the code, not by hash: the title has a
//! `CS_RaytracingResolve` for each material, more than a player's saved shaders hold.

use crate::gfx10::{self, Encoding, Instruction};
use crate::ir::Reg;

/// One unpacking of a probe word: `v_lshrrev_b32_e32 hi, 16, word` and
/// `v_and_b32_e32 lo, 0xffff, word` next to each other, in either order, at `at` (12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Site {
    pub at: usize,
    pub word: u8,
    pub lo: u8,
    pub hi: u8,
}

/// Where a program's code changes: its unpackings, and the VGPR the new one keeps its shift in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub sites: Vec<Site>,
    pub scratch: u8,
}

/// The bytes a site takes.
const SITE_BYTES: usize = 12;
/// The mark of a word in the wider form.
#[cfg(test)]
pub(crate) const MARK: u32 = 1 << 31;

const S_NOP: u32 = 0xBF80_0000;

// GFX10 opcodes (VOP2, VOP3).
const V_LSHRREV_B32: u32 = 0x16;
const V_AND_B32: u32 = 0x1B;
const V_LSHL_ADD_U32: u32 = 0x346;
const V_BFE_U32: u32 = 0x148;

/// Operand codes: an inline integer, a VGPR, the literal.
const fn int(n: u32) -> u32 {
    128 + n
}
const fn vgpr(r: u8) -> u32 {
    256 + r as u32
}
const LITERAL: u32 = 0xFF;

fn vop2(op: u32, vdst: u8, src0: u32, vsrc1: u8) -> u32 {
    (op << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | src0
}

fn vop3(op: u32, vdst: u8, src0: u32, src1: u32, src2: u32) -> [u32; 2] {
    [
        (0x35 << 26) | (op << 16) | u32::from(vdst),
        src0 | (src1 << 9) | (src2 << 18),
    ]
}

/// `s_branch` at `from` to `to`, if the offset fits.
fn s_branch(from: usize, to: usize) -> Option<u32> {
    let delta = (to as i64 - (from as i64 + 4)) / 4;
    i16::try_from(delta)
        .ok()
        .map(|d| 0xBF82_0000 | u32::from(d as u16))
}

/// `v_lshrrev_b32_e32 hi, 16, word`: (hi, word).
fn lshr_16(w: u32) -> Option<(u8, u8)> {
    (w & 0xFE00_01FF == (V_LSHRREV_B32 << 25) | int(16))
        .then_some((((w >> 17) & 0xFF) as u8, ((w >> 9) & 0xFF) as u8))
}

/// `v_and_b32_e32 lo, 0xffff, word`: (lo, word).
fn and_ffff(words: &[u32]) -> Option<(u8, u8)> {
    let w = *words.first()?;
    (w & 0xFE00_01FF == (V_AND_B32 << 25) | LITERAL && words.get(1) == Some(&0xFFFF))
        .then_some((((w >> 17) & 0xFF) as u8, ((w >> 9) & 0xFF) as u8))
}

/// `v_lshl_add_u32 _, lo, 7, hi` with no modifier.
fn slot_of(inst: &Instruction, lo: u8, hi: u8) -> bool {
    inst.encoding == Encoding::Vop3
        && inst.words.len() == 2
        && inst.words[0] & 0xFFFF_FF00 == (0x35 << 26) | (V_LSHL_ADD_U32 << 16)
        && inst.words[1] == vgpr(lo) | (int(7) << 9) | (vgpr(hi) << 18)
}

/// Whether the code can hold the title's unpacking at all: a cheap look before decoding.
fn may_hold(code: &[u8]) -> bool {
    let words: Vec<u32> = code
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
        .collect();
    words.windows(2).any(|w| and_ffff(w).is_some())
        && words.windows(2).any(|w| {
            w[0] & 0xFFFF_FF00 == (0x35 << 26) | (V_LSHL_ADD_U32 << 16)
                && (w[1] >> 9) & 0x1FF == int(7)
        })
}

/// The plan for `code` (the program's code as stored, after `by_hash::CODE`'s rules) of a program
/// of `vgprs` VGPRs, or `None` if it has no unpacking of a probe word, or one this rule cannot
/// move.
pub(crate) fn plan(code: &[u8], vgprs: u16) -> Option<Plan> {
    if !may_hold(code) {
        return None;
    }
    let list = gfx10::decode(code).ok()?;
    let mut sites = Vec::new();
    for (i, pair) in list.windows(2).enumerate() {
        let (a, b) = (&pair[0], &pair[1]);
        if a.offset + 4 * a.words.len() != b.offset {
            continue;
        }
        let (lshr, and) = match (
            lshr_16(a.words[0]),
            and_ffff(&b.words),
            and_ffff(&a.words),
            lshr_16(b.words[0]),
        ) {
            (Some(l), Some(n), _, _) if a.words.len() == 1 => (l, n),
            (_, _, Some(n), Some(l)) if b.words.len() == 1 => (l, n),
            _ => continue,
        };
        let ((hi, word), (lo, word2)) = (lshr, and);
        // The second reads the word the first did: the first does not write it.
        let first = if a.words.len() == 1 { hi } else { lo };
        if word != word2 || lo == hi || first == word {
            continue;
        }
        // The pair's two halves make a ray's slot somewhere after it.
        if !list[i + 2..].iter().any(|inst| slot_of(inst, lo, hi)) {
            continue;
        }
        sites.push(Site {
            at: a.offset,
            word,
            lo,
            hi,
        });
    }
    if sites.is_empty() {
        return None;
    }
    // No branch may land on the second instruction of a pair: it would skip the new unpacking.
    let before = |at: usize| {
        list.partition_point(|i| i.offset < at)
            .checked_sub(1)
            .map(|n| &list[n])
    };
    for inst in &list {
        let to = match gfx10::control(inst, code.len(), before).ok()? {
            gfx10::Flow::Jump(to) | gfx10::Flow::Branch(to) => to,
            _ => continue,
        };
        if sites.iter().any(|s| to > s.at && to < s.at + SITE_BYTES) {
            return None;
        }
    }
    // A VGPR no instruction names (a `v_movrel*` names every one from its base to the program's
    // last): the first above the program's and every one named, as `sites` takes its spare
    // ones, or else the highest that none names.
    let mut named = [false; 256];
    for inst in &list {
        let Some(ir) = crate::ir::inst_of(inst.clone(), false, vgprs).ok()? else {
            continue;
        };
        for (reg, _) in ir.reads.iter().chain(&ir.writes) {
            if let Reg::V(r) = reg {
                named[usize::from(*r)] = true;
            }
        }
    }
    let above = named
        .iter()
        .rposition(|&n| n)
        .map_or(0, |r| r + 1)
        .max(usize::from(vgprs));
    let scratch = match u8::try_from(above) {
        Ok(r) => r,
        Err(_) => (0..=255u8).rev().find(|&r| !named[usize::from(r)])?,
    };
    // Both branches of each site within reach.
    let mut end = code.len();
    for s in &sites {
        s_branch(s.at, end)?;
        end += 4 * STRETCH_WORDS;
        s_branch(end - 4, s.at + SITE_BYTES)?;
    }
    Some(Plan { sites, scratch })
}

/// The words of a site's stretch, with the branch back.
const STRETCH_WORDS: usize = 9;

/// The stretch of `s`, standing at `at`.
fn stretch(s: &Site, scratch: u8, at: usize) -> [u32; STRETCH_WORDS] {
    let t = scratch;
    let [shift0, shift1] = vop3(V_LSHL_ADD_U32, t, vgpr(t), int(2), int(16));
    let [bfe0, bfe1] = vop3(V_BFE_U32, s.lo, vgpr(s.word), int(0), vgpr(t));
    let and = vop2(V_AND_B32, s.hi, LITERAL, s.word);
    let lshr = vop2(V_LSHRREV_B32, s.hi, vgpr(t), s.hi);
    let back = s_branch(at + 4 * (STRETCH_WORDS - 1), s.at + SITE_BYTES).expect("in reach (plan)");
    let mark = vop2(V_LSHRREV_B32, t, int(31), s.word);
    if s.hi != s.word {
        // hi first: lo may be the word's own register.
        [
            mark,
            shift0,
            shift1,
            and,
            0x7FFF_FFFF,
            lshr,
            bfe0,
            bfe1,
            back,
        ]
    } else {
        // hi is the word's register: lo first.
        [
            mark,
            shift0,
            shift1,
            bfe0,
            bfe1,
            and,
            0x7FFF_FFFF,
            lshr,
            back,
        ]
    }
}

/// Moves each unpacking of `plan` behind the end of `code`.
pub(crate) fn widen(code: &mut Vec<u8>, plan: &Plan) {
    for s in &plan.sites {
        let at = code.len();
        let jump = s_branch(s.at, at).expect("in reach (plan)");
        for (i, w) in [jump, S_NOP, S_NOP].into_iter().enumerate() {
            code[s.at + 4 * i..s.at + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
        for w in stretch(s, plan.scratch, at) {
            code.extend_from_slice(&w.to_le_bytes());
        }
    }
}

/// What the new unpacking gives for `word`: (lo, hi).
#[cfg(test)]
pub(crate) fn unpack(word: u32) -> (u32, u32) {
    let s = 16 + 4 * (word >> 31);
    (word & ((1 << s) - 1), (word & 0x7FFF_FFFF) >> s)
}

/// What the writers write for a probe and a ray.
#[cfg(test)]
pub(crate) fn pack(probe: u32, ray: u32) -> u32 {
    if probe < 1 << 16 {
        probe | ray << 16
    } else {
        probe | ray << 20 | MARK
    }
}

/// Runs the VALU and branch words this rule and `by_hash::PROBE_WORD_WRITERS` write, on one
/// lane: the instructions they use, as the ISA has them.
#[cfg(test)]
pub(crate) fn run(code: &[u8], from: usize, until: usize, v: &mut [u32; 256]) {
    let list = gfx10::decode(code).unwrap();
    let mut at = from;
    let mut steps = 0;
    while at != until {
        steps += 1;
        assert!(steps < 64, "no way to {until:#x}");
        let inst = list
            .iter()
            .find(|i| i.offset == at)
            .unwrap_or_else(|| panic!("nothing decoded at {at:#x}"));
        let w = &inst.words;
        let src = |code: u32, v: &[u32; 256], lit: Option<u32>| match code {
            256..=511 => v[(code - 256) as usize],
            128..=192 => code - 128,
            193..=208 => (-((code - 192) as i32)) as u32,
            0xFF => lit.unwrap(),
            _ => panic!("operand {code:#x}"),
        };
        let next = at + 4 * w.len();
        match (inst.encoding, inst.name().unwrap()) {
            (Encoding::Sopp, "s_branch") => {
                at = (next as i64 + 4 * i64::from(w[0] as u16 as i16)) as usize;
                continue;
            }
            (Encoding::Sopp, "s_nop") => {}
            (Encoding::Vop2, name) => {
                let lit = w.get(1).copied();
                let (s0, s1) = (src(w[0] & 0x1FF, v, lit), v[((w[0] >> 9) & 0xFF) as usize]);
                v[((w[0] >> 17) & 0xFF) as usize] = match name {
                    "v_lshrrev_b32" => s1 >> (s0 & 31),
                    "v_lshlrev_b32" => s1 << (s0 & 31),
                    "v_and_b32" => s0 & s1,
                    "v_or_b32" => s0 | s1,
                    "v_min_u32" => s0.min(s1),
                    n => panic!("{n}"),
                };
            }
            (Encoding::Vop3, name) => {
                assert_eq!(w[0] & 0xFF00, 0, "modifiers");
                assert_eq!(w[1] >> 27, 0, "modifiers");
                let lit = w.get(2).copied();
                let [a, b, c] = [w[1] & 0x1FF, (w[1] >> 9) & 0x1FF, (w[1] >> 18) & 0x1FF]
                    .map(|s| src(s, v, lit));
                v[(w[0] & 0xFF) as usize] = match name {
                    "v_lshl_add_u32" => (a << (b & 31)).wrapping_add(c),
                    "v_lshl_or_b32" => (a << (b & 31)) | c,
                    "v_or3_b32" => a | b | c,
                    "v_bfe_u32" => {
                        let (off, width) = (b & 31, c & 31);
                        if width == 0 {
                            0
                        } else {
                            (a >> off) & (u32::MAX >> (32 - width))
                        }
                    }
                    n => panic!("{n}"),
                };
            }
            (e, n) => panic!("{e:?} {n} at {at:#x}"),
        }
        at = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program with the title's unpacking: the load, the pair in the order given, a branch over
    /// a block, the slot, the end.
    fn program(lshr_first: bool, word: u8, lo: u8, hi: u8) -> Vec<u8> {
        // v_mov_b32_e32 word, s0; s_nop 0
        let mut w = vec![(0x3F << 25) | (u32::from(word) << 17) | (1 << 9), S_NOP];
        let lshr = vop2(V_LSHRREV_B32, hi, int(16), word);
        let and = [vop2(V_AND_B32, lo, LITERAL, word), 0xFFFF];
        if lshr_first {
            w.push(lshr);
            w.extend(and);
        } else {
            w.extend(and);
            w.push(lshr);
        }
        w.push(0xBF85_0001); // s_cbranch_scc1 over the next word
        w.push(S_NOP);
        w.extend(vop3(V_LSHL_ADD_U32, 9, vgpr(lo), int(7), vgpr(hi)));
        w.push(0xBF81_0000); // s_endpgm
        w.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn the_form_is_the_titles_below_65536_and_reaches_a_million() {
        for probe in [0, 1, 777, 65_534, 65_535] {
            for ray in [0, 1, 64, 127] {
                assert_eq!(pack(probe, ray), probe | ray << 16);
                assert_eq!(unpack(pack(probe, ray)), (probe, ray));
            }
        }
        for probe in [
            65_536,
            65_537,
            77_399,
            129_599,
            172_799,
            518_399,
            (1 << 20) - 1,
        ] {
            for ray in [0, 1, 64, 127] {
                let w = pack(probe, ray);
                assert_eq!(w & 0x7800_0000, 0);
                assert_eq!(unpack(w), (probe, ray));
                assert!((probe << 7) + ray < 1 << 27);
            }
        }
        // Any word without the mark: as the title unpacks it.
        for w in [
            0u32,
            0xFFFF,
            0x1_0000,
            0x0870_0D6F,
            0x7FFF_FFFF,
            0x1234_5678,
        ] {
            assert_eq!(unpack(w), (w & 0xFFFF, w >> 16));
        }
    }

    #[test]
    fn a_site_moves_behind_the_end_and_unpacks_both_forms() {
        for (lshr_first, word, lo, hi) in [
            (true, 0, 0, 3),
            (false, 0, 6, 5),
            (true, 4, 4, 2),
            (false, 7, 1, 7),
        ] {
            let code = program(lshr_first, word, lo, hi);
            // Above the program's VGPRs, or the highest free one where it has all 256.
            assert_eq!(plan(&code, 256).map(|p| p.scratch), Some(255));
            let plan = plan(&code, 12).expect("a site");
            assert_eq!(
                plan.sites,
                [Site {
                    at: 8,
                    word,
                    lo,
                    hi
                }]
            );
            assert_eq!(plan.scratch, 12);
            let mut widened = code.clone();
            widen(&mut widened, &plan);
            assert_eq!(widened.len(), code.len() + 4 * STRETCH_WORDS);
            assert_eq!(widened[..8], code[..8], "only the pair changes");
            assert_eq!(widened[20..code.len()], code[20..], "only the pair changes");
            // Every word, both forms: the registers the pair wrote hold what the title's pair
            // gives for a word without the mark, and the probe and the ray for one with it.
            let mut cases: Vec<u32> = vec![0, 0xFFFF, 0x7F_FFFF, 0x7FFF_FFFF, 0x0870_0D6F];
            cases.extend(
                [(65_536, 0), (77_399, 127), ((1 << 20) - 1, 127), (300, 5)]
                    .map(|(p, r)| pack(p, r)),
            );
            for w in cases {
                let mut v = [0xDEAD_BEEFu32; 256];
                v[usize::from(word)] = w;
                let mut title = v;
                run(&code, 8, 20, &mut title);
                run(&widened, 8, 20, &mut v);
                let want = if w & MARK == 0 {
                    (title[usize::from(lo)], title[usize::from(hi)])
                } else {
                    unpack(w)
                };
                assert_eq!((v[usize::from(lo)], v[usize::from(hi)]), want, "{w:#x}");
                if w & MARK == 0 {
                    assert_eq!(want, (w & 0xFFFF, w >> 16));
                }
                // Nothing else changes but the scratch register.
                for r in (0..=255).filter(|&r| r != lo && r != hi && r != plan.scratch) {
                    assert_eq!(v[usize::from(r)], title[usize::from(r)], "v{r}");
                }
            }
        }
    }

    #[test]
    fn no_plan_without_the_slot_or_with_a_branch_into_the_pair() {
        let mut code = program(true, 0, 0, 3);
        // The slot of other registers.
        let at = code.len() - 12;
        code[at + 4..at + 8]
            .copy_from_slice(&(vgpr(1) | (int(7) << 9) | (vgpr(3) << 18)).to_le_bytes());
        assert_eq!(plan(&code, 12), None);
        // A branch onto the and.
        let mut code = program(true, 0, 0, 3);
        code[20..24].copy_from_slice(&0xBF85_FFFDu32.to_le_bytes()); // s_cbranch_scc1 to 12
        assert_eq!(plan(&code, 12), None);
        // The first of the pair writes the word the second reads.
        for (lshr_first, word, lo, hi) in [(true, 4, 2, 4), (false, 7, 7, 1)] {
            assert_eq!(plan(&program(lshr_first, word, lo, hi), 12), None);
        }
        // A branch onto the pair's first instruction moves with it.
        let mut code = program(true, 0, 0, 3);
        code[20..24].copy_from_slice(&0xBF85_FFFCu32.to_le_bytes()); // s_cbranch_scc1 to 8
        assert!(plan(&code, 12).is_some());
    }
}
