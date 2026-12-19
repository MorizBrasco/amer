//! Ported from VODKA (skuza-oss/vodka, crates/larp-shader/src/emit/postfx.rs, GPL-3.0-or-later),
//! which ported it from Darner (TrustNo1, release v2026.12.04.01): Darner took the vignette from
//! a VIctory-MTrv0-Ultra build and the gradient after ZiZc3's VI-Patch "No Dark Edges". Only the
//! vignette and dark screen edge strips are carried over here.
//!
//! The screen effects left out at the settings' request (each kept unless asked): the
//! composite's vignette (the `F10` `vignette` row, `LARP_VIGNETTE=0`) and the screen gradient
//! behind the dark screen edges (`dark_edges`, `LARP_DARK_EDGES=0`; in the composite and in the
//! local-exposure grid's copy of it together). `larp-gpu`'s `shader_cache` takes them from the
//! settings and sets them around each translation ([`with_postfx_strips`]). A program a code rule
//! by hash applies to is left as it is.
//!
//! The console code is patched before translation, and only where a program has exactly the
//! shape looked for; any other is left as it is.

use super::Container;
use crate::dxbc::FourCC;
use crate::gfx10::{self, Fields, Operand};
use crate::native::{HwStage, NativeProgram};

/// Which effects a translation leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Strips {
    pub vignette: bool,
    pub gradient: bool,
}

impl Strips {
    pub fn any(self) -> bool {
        self != Strips::default()
    }
}

thread_local! {
    /// What this thread's translations leave out.
    static STRIPS: std::cell::Cell<Strips> = const {
        std::cell::Cell::new(Strips {
            vignette: false,
            gradient: false,
        })
    };
}

/// `s_cbranch_scc1 +83` and the `s_branch +83` that replaces it.
const GUARD: u32 = 0xbf85_0053;
const ALWAYS: u32 = 0xbf82_0053;

/// Runs `f` with `strips` left out of what it translates. The strips before
/// are put back when `f` returns or unwinds.
pub fn with_postfx_strips<R>(strips: Strips, f: impl FnOnce() -> R) -> R {
    struct Restore(Strips);
    impl Drop for Restore {
        fn drop(&mut self) {
            STRIPS.set(self.0);
        }
    }
    let _restore = Restore(STRIPS.replace(strips));
    f()
}

/// The vignette's guard (`PS_Composite*` and `PS_LateComposite` share an
/// inline `ApplyVignette` block behind one constant): `s_buffer_load_dwordx4 s[d:d+3], _, 544` ; `s_waitcnt` ;
/// `s_cmp_eq_u32 s[d+3], 0` ; `s_cbranch_scc1 +83`. The branch's byte offset.
fn vignette_branch(native: &NativeProgram) -> Option<(usize, u32)> {
    if native.stage != HwStage::Ps {
        return None;
    }
    let insns = gfx10::decode(&native.code).ok()?;
    insns.windows(4).find_map(|w| {
        let [load, wait, cmp, branch] = w else {
            return None;
        };
        if load.name() != Some("s_buffer_load_dwordx4")
            || wait.name() != Some("s_waitcnt")
            || cmp.name() != Some("s_cmp_eq_u32")
            || branch.name() != Some("s_cbranch_scc1")
            || branch.words.first().copied() != Some(GUARD)
        {
            return None;
        }
        let Fields::Smem {
            data: Some(Operand::Scalar { code: d, dwords: 4 }),
            offset: 544,
            ..
        } = load.fields(native.wave64)
        else {
            return None;
        };
        let Fields::Sop { src, .. } = cmp.fields(native.wave64) else {
            return None;
        };
        let weight = [
            Operand::Scalar {
                code: d.saturating_add(3),
                dwords: 1,
            },
            Operand::Const(128),
        ];
        (src.as_slice() == weight).then_some((branch.offset, ALWAYS))
    })
}

/// The PostFX composite's screen gradient (the dark screen edges, `LARP_DARK_EDGES=0`,
/// the timecycle's `postfx_grad_*`: at night its top is multiplied by 0.1
/// and its bottom by 0.3, with a part the card works out from the picture;
/// the "dark edges" VI-Patch takes away on the PS5). In
/// `PS_Composite*_97148495` a colour from top to bottom (constants from
/// 0x290, sixteen dwords; lerps on the pixel's height, `v_fmac_f32 g, x,
/// v5`) and one from left to right (from 0x2d0; lerps on its width, `...,
/// v4`) are made at the pixel's place, and before the first
/// `s_cbranch_scc1` after the second load the scene's colour is multiplied
/// by both, a channel at a time, in six one-word `v_mul_legacy_f32` (in a
/// row in some variants, among other instructions in others): `a = gv * c`
/// (`gv` last written by a lerp on v5, `c` not) and `a' = a * gh` (`a` last
/// written by one of those, `gh` by a lerp on v4). Returns the six
/// instructions' byte offsets and their replacements, the same multiplies
/// by 1.0 (`a = 1.0 * c`, `a' = 1.0 * a`), so the colour goes on unchanged.
/// Anything else (not three of each, a product taken twice) is left alone.
fn find_postfx_gradient_muls(native: &NativeProgram) -> Option<[(usize, u32); 6]> {
    if native.stage != HwStage::Ps {
        return None;
    }
    let insns = gfx10::decode(&native.code).ok()?;
    let load16 = |i: &gfx10::Instruction, at: i32| {
        i.name() == Some("s_buffer_load_dwordx16")
            && matches!(i.fields(native.wave64), Fields::Smem { data: Some(Operand::Scalar { dwords: 16, .. }), offset, .. } if offset == at)
    };
    let start = insns.iter().position(|i| load16(i, 0x290))?;
    let horizontal = start + insns[start..].iter().position(|i| load16(i, 0x2d0))?;
    let end = horizontal
        + insns[horizontal..]
            .iter()
            .position(|i| i.name() == Some("s_cbranch_scc1"))?;
    let last_writer = |k: usize, r: u32| (start..k).rev().find(|&j| writes_vgpr(&insns[j], r));
    let lerp_on = |k: usize, r: u32, uv: u32| {
        last_writer(k, r).is_some_and(|j| matches!(insns[j].words.as_slice(), &[w] if w >> 25 == 0x2b && (w >> 9) & 0xff == uv))
    };
    // (vdst, vsrc1, src0 as a VGPR) of a one-word VOP2 v_mul_legacy_f32.
    let mul = |i: &gfx10::Instruction| -> Option<(u32, u32, u32)> {
        let &[w] = i.words.as_slice() else {
            return None;
        };
        let src0 = w & 0x1ff;
        (i.name() == Some("v_mul_legacy_f32") && w >> 25 == 0x07 && src0 >= 256)
            .then(|| ((w >> 17) & 0xff, (w >> 9) & 0xff, src0 - 256))
    };
    let mut firsts: Vec<(usize, u32, u32)> = Vec::new();
    let mut seconds: Vec<(usize, u32, u32, usize)> = Vec::new();
    for k in horizontal..end {
        let Some((d, s1, s0)) = mul(&insns[k]) else {
            continue;
        };
        let pair = [(s0, s1), (s1, s0)];
        if let Some(&(_, c)) = pair
            .iter()
            .find(|&&(g, c)| lerp_on(k, g, 5) && !lerp_on(k, c, 5))
        {
            firsts.push((k, d, c));
        } else if let Some((a, j)) = pair.iter().find_map(|&(a, h)| {
            let j = last_writer(k, a)?;
            (lerp_on(k, h, 4) && firsts.iter().any(|f| f.0 == j)).then_some((a, j))
        }) {
            seconds.push((k, d, a, j));
        }
    }
    if firsts.len() != 3 || seconds.len() != 3 {
        return None;
    }
    let mut paired: Vec<usize> = seconds.iter().map(|s| s.3).collect();
    paired.sort_unstable();
    paired.dedup();
    if paired.len() != 3 {
        return None;
    }
    const ONE: u32 = 0xf2; // the inline constant 1.0
    let op = |vdst: u32, vsrc1: u32| 0x0e00_0000 | (vdst << 17) | (vsrc1 << 9) | ONE;
    let mut out = [(0, 0); 6];
    for (n, (k, d, src)) in firsts
        .iter()
        .copied()
        .chain(seconds.iter().map(|&(k, d, a, _)| (k, d, a)))
        .enumerate()
    {
        out[n] = (insns[k].offset, op(d, src));
    }
    Some(out)
}

/// The local-exposure grid's copy of the screen gradient: the PostFX
/// composite picks its local exposure out of a bilateral grid by the
/// brightness of its colour after the gradient, and
/// `BilateralGrid:CS_ComputeLuminanceBilateralGrid_fd055897` builds that grid
/// from the scene multiplied by the same gradient (worked out again from the
/// same constants and lerped on the pixel's place). With the gradient taken
/// out of the composite alone the brightness looked up is not the one the
/// grid was built from: blocks of the grid's size, lighter or darker, show
/// wherever bright and dark meet (the sky at trees, poles, clouds and the
/// sun; seen 2026-11-30). So it is taken out here too: three
/// `v_mul_legacy_f32 a = g * c` (`c` last written by an image sample, `g` by
/// a one-word `v_fmac_f32` lerp on one register) and three `a' = a * h` (`a`
/// one of those products, `h` a lerp on another register) in the program,
/// made multiplies by 1.0 as in [`find_postfx_gradient_muls`]. Anything else
/// is left alone.
fn find_grid_gradient_muls(native: &NativeProgram) -> Option<[(usize, u32); 6]> {
    if native.stage != HwStage::Cs {
        return None;
    }
    let insns = gfx10::decode(&native.code).ok()?;
    let last_writer = |k: usize, r: u32| (0..k).rev().find(|&j| writes_vgpr(&insns[j], r));
    // The register a one-word `v_fmac_f32` that last wrote `r` lerps on.
    let lerp_on = |k: usize, r: u32| {
        last_writer(k, r).and_then(|j| match insns[j].words.as_slice() {
            &[w] if w >> 25 == 0x2b => Some((w >> 9) & 0xff),
            _ => None,
        })
    };
    let sampled = |k: usize, r: u32| {
        last_writer(k, r).is_some_and(|j| insns[j].words.first().is_some_and(|w| w >> 26 == 0x3c))
    };
    let mul = |i: &gfx10::Instruction| -> Option<(u32, u32, u32)> {
        let &[w] = i.words.as_slice() else {
            return None;
        };
        let src0 = w & 0x1ff;
        (i.name() == Some("v_mul_legacy_f32") && w >> 25 == 0x07 && src0 >= 256)
            .then(|| ((w >> 17) & 0xff, (w >> 9) & 0xff, src0 - 256))
    };
    // (index, vdst, colour, lerp register) and (index, vdst, product, its first's index, lerp register).
    let mut firsts: Vec<(usize, u32, u32, u32)> = Vec::new();
    let mut seconds: Vec<(usize, u32, u32, usize, u32)> = Vec::new();
    for k in 0..insns.len() {
        let Some((d, s1, s0)) = mul(&insns[k]) else {
            continue;
        };
        let pair = [(s0, s1), (s1, s0)];
        if let Some((c, x)) = pair
            .iter()
            .find_map(|&(g, c)| Some((c, lerp_on(k, g).filter(|_| sampled(k, c))?)))
        {
            firsts.push((k, d, c, x));
        } else if let Some((a, j, y)) = pair.iter().find_map(|&(a, h)| {
            let j = last_writer(k, a)?;
            firsts.iter().any(|f| f.0 == j).then_some(())?;
            Some((a, j, lerp_on(k, h)?))
        }) {
            seconds.push((k, d, a, j, y));
        }
    }
    if firsts.len() != 3 || seconds.len() != 3 {
        return None;
    }
    let (x, y) = (firsts[0].3, seconds[0].4);
    if x == y || firsts.iter().any(|f| f.3 != x) || seconds.iter().any(|s| s.4 != y) {
        return None;
    }
    let mut paired: Vec<usize> = seconds.iter().map(|s| s.3).collect();
    paired.sort_unstable();
    paired.dedup();
    if paired.len() != 3 {
        return None;
    }
    const ONE: u32 = 0xf2; // the inline constant 1.0
    let op = |vdst: u32, vsrc1: u32| 0x0e00_0000 | (vdst << 17) | (vsrc1 << 9) | ONE;
    let mut out = [(0, 0); 6];
    for (n, (k, d, src)) in firsts
        .iter()
        .map(|&(k, d, c, _)| (k, d, c))
        .chain(seconds.iter().map(|&(k, d, a, _, _)| (k, d, a)))
        .enumerate()
    {
        out[n] = (insns[k].offset, op(d, src));
    }
    Some(out)
}

/// Whether `i` may write VGPR `r` (by encoding; memory loads counted as
/// writing four registers, so that a doubt never makes a match).
fn writes_vgpr(i: &gfx10::Instruction, r: u32) -> bool {
    let Some(&w) = i.words.first() else {
        return false;
    };
    let w1 = i.words.get(1).copied().unwrap_or(0);
    let span = |base: u32, n: u32| (base..base + n).contains(&r);
    if w >> 31 == 0 {
        // VOP2, VOP1 (0x3f; v_readfirstlane writes an SGPR), VOPC (0x3e: VCC).
        return match w >> 25 {
            0x3e => false,
            0x3f => (w >> 9) & 0xff != 2 && (w >> 17) & 0xff == r,
            _ => (w >> 17) & 0xff == r,
        };
    }
    match w >> 26 {
        0x35 => (w >> 16) & 0x3ff >= 0x100 && w & 0xff == r, // VOP3 (compares write SGPRs)
        0x33 => w & 0xff == r,                               // VOP3P
        0x32 => (w >> 18) & 0xff == r,                       // VINTRP
        0x3c => span((w1 >> 8) & 0xff, ((w >> 8) & 0xf).count_ones().max(1)), // MIMG
        0x38 => span((w1 >> 8) & 0xff, 4),                   // MUBUF / MTBUF
        0x36 | 0x37 => span(w1 >> 24, 4),                    // DS, FLAT / GLOBAL
        _ => false,
    }
}

/// The gradient multiplies [`apply`] makes into multiplies by 1.0
/// in `native`: the composite's or the grid's.
fn gradient_muls(native: &NativeProgram) -> Option<[(usize, u32); 6]> {
    find_postfx_gradient_muls(native).or_else(|| find_grid_gradient_muls(native))
}

/// Whether a code rule by hash applies to `native` on this host
/// ([`super::by_hash`]): such a program is left as it is, as the rule is
/// keyed by the code as stored, which a strip would change.
fn ruled(native: &NativeProgram) -> bool {
    super::by_hash::code_rules(&native.code).next().is_some()
}

/// Every word `strips` changes in `native`: byte offset and replacement.
/// All are found in the program as it was.
fn patches(native: &NativeProgram, strips: Strips) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    if !strips.any() || ruled(native) {
        return out;
    }
    if strips.vignette {
        out.extend(vignette_branch(native));
    }
    if strips.gradient {
        out.extend(gradient_muls(native).into_iter().flatten());
    }
    out
}

/// Patches `native` with what [`with_postfx_strips`] asks.
pub(super) fn apply(native: &mut NativeProgram) {
    let found = patches(native, STRIPS.get());
    for &(at, word) in &found {
        native.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
}

/// Which of `asked` change something in the program of `container`: the
/// composite's, or for the gradient also the local-exposure grid's compute
/// program that carries a copy of it.
pub fn postfx_strips_for(container: &[u8], asked: Strips) -> Strips {
    const GRID: &[u8] = b"ComputeLuminanceBilateralGrid";
    let none = Strips::default();
    // (cheap tests first: this is asked of every shader while an effect is left out)
    let composite = container.len() <= 16_384 && container.windows(9).any(|w| w == b"Composite");
    let grid = asked.gradient
        && container.len() <= 65_536
        && container.windows(GRID.len()).any(|w| w == GRID);
    if !asked.any() || !composite && !grid {
        return none;
    }
    let Ok(c) = Container::parse(container) else {
        return none;
    };
    let Some(dxil) = c.part(FourCC::DXIL) else {
        return none;
    };
    let Ok(programs) = crate::native_programs(dxil.data) else {
        return none;
    };
    // (a program a code rule applies to is left as it is: [`patches`])
    let has =
        |find: &dyn Fn(&NativeProgram) -> bool| programs.iter().filter(|p| !ruled(p)).any(find);
    Strips {
        vignette: asked.vignette && composite && has(&|p| vignette_branch(p).is_some()),
        gradient: asked.gradient
            && has(&|p| {
                composite && find_postfx_gradient_muls(p).is_some()
                    || grid && find_grid_gradient_muls(p).is_some()
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDPGM: u32 = 0xbf81_0000;
    const NOP: u32 = 0xbf80_0000;
    const WAIT: u32 = 0xbf8c_0000;
    const SCC1: u32 = 0xbf85_0000;
    const VIGNETTE: Strips = Strips {
        vignette: true,
        gradient: false,
    };
    const GRADIENT: Strips = Strips {
        vignette: false,
        gradient: true,
    };

    fn program(stage: HwStage, words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage,
            wave64: true,
            vgprs: 64,
            layout: Vec::new(),
            used: Vec::new(),
            io: Default::default(),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    /// `s_buffer_load_dwordx4` (op 10) or `x16` (op 12) into `s[sdata..]`.
    fn load(op: u32, sdata: u32, offset: u32) -> [u32; 2] {
        [0xf400_0000 | op << 18 | sdata << 6, 0xfa00_0000 | offset]
    }

    /// A guard: the load, the wait, `s_cmp_eq_u32 s11, 0`, a branch of
    /// `skip` dwords, and room for it to land in.
    fn guarded(offset: u32, skip: u32) -> NativeProgram {
        let mut words = load(10, 8, offset).to_vec();
        words.extend([WAIT, 0xbf06_800b, SCC1 | skip]);
        words.resize(words.len() + skip as usize, NOP);
        words.push(ENDPGM);
        program(HwStage::Ps, &words)
    }

    /// One-word VOP2 with a VGPR `src0`: `v_mul_legacy_f32` 7, `v_fmac_f32` 43.
    fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
        op << 25 | vdst << 17 | vsrc1 << 9 | (256 + src0)
    }

    /// The composite's gradient: lerps on v5 into v10..13 and on v4 into
    /// v13..16, the colour v0..3 multiplied by both.
    fn composite() -> NativeProgram {
        let mut words = load(12, 16, 0x290).to_vec();
        words.extend(load(12, 32, 0x2d0));
        words.push(WAIT);
        for c in 0..3 {
            words.push(vop2(43, 10 + c, 20, 5));
            words.push(vop2(43, 13 + c, 21, 4));
        }
        for c in 0..3 {
            words.push(vop2(7, 30 + c, 10 + c, c));
            words.push(vop2(7, 33 + c, 30 + c, 13 + c));
        }
        words.extend([SCC1, ENDPGM]);
        program(HwStage::Ps, &words)
    }

    /// The grid's copy: the colour sampled into v0..3 (`image_sample`),
    /// lerps on v40 and v41.
    fn grid() -> NativeProgram {
        let mut words = vec![0xf080_0708, 0x0000_0008, WAIT];
        for c in 0..3 {
            words.push(vop2(43, 10 + c, 20, 40));
            words.push(vop2(43, 13 + c, 21, 41));
        }
        for c in 0..3 {
            words.push(vop2(7, 30 + c, 10 + c, c));
            words.push(vop2(7, 33 + c, 30 + c, 13 + c));
        }
        words.push(ENDPGM);
        program(HwStage::Cs, &words)
    }

    fn names(p: &NativeProgram, at: &[(usize, u32)]) -> Vec<&'static str> {
        let insns = gfx10::decode(&p.code).unwrap();
        at.iter()
            .map(|&(a, _)| {
                insns
                    .iter()
                    .find(|i| i.offset == a)
                    .unwrap()
                    .name()
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn the_vignette_guard_becomes_a_branch_only_when_asked() {
        let mut p = guarded(544, 83);
        let original = p.code.clone();
        apply(&mut p);
        with_postfx_strips(GRADIENT, || apply(&mut p));
        assert_eq!(p.code, original);
        with_postfx_strips(VIGNETTE, || apply(&mut p));
        assert_eq!(p.code[16..20], ALWAYS.to_le_bytes());
        assert_eq!(p.code[..16], original[..16]);
        assert_eq!(p.code[20..], original[20..]);
        assert_eq!(gfx10::decode(&p.code).unwrap()[3].name(), Some("s_branch"));
        assert!(patches(&guarded(540, 83), VIGNETTE).is_empty());
    }

    #[test]
    fn the_gradient_multiplies_become_multiplies_by_one() {
        for mut p in [composite(), grid()] {
            let found = patches(&p, GRADIENT);
            assert_eq!(found.len(), 6);
            assert_eq!(names(&p, &found), ["v_mul_legacy_f32"; 6]);
            // src0 is the inline 1.0, vsrc1 what was multiplied.
            assert!(found.iter().all(|&(_, w)| w & 0x1ff == 0xf2));
            let sources: Vec<u32> = found.iter().map(|&(_, w)| (w >> 9) & 0xff).collect();
            assert_eq!(sources, [0, 1, 2, 30, 31, 32]);
            with_postfx_strips(GRADIENT, || apply(&mut p));
            for &(at, w) in &found {
                assert_eq!(p.code[at..at + 4], w.to_le_bytes());
            }
            assert_eq!(names(&p, &found), ["v_mul_legacy_f32"; 6]);
        }
    }

    #[test]
    fn a_gradient_short_of_three_channels_is_left_alone() {
        let mut p = grid();
        // The last multiply becomes `s_nop`.
        let last = p.code.len() - 8;
        p.code[last..last + 4].copy_from_slice(&NOP.to_le_bytes());
        assert!(patches(&p, GRADIENT).is_empty());
    }
}
