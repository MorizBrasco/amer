// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The engine's samplers (`docs/PC_RENDER.md`, "The device").
//!
//! It describes one in the console's words, which name the fields of the card there, and has 16 bytes for it, into which a description of the PC's
//! does not fit. So what is written there is a number: which one of those made so far it is.
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

use super::records::Numbers;

const TAG: u32 = u32::from_le_bytes(*b"smPC");
/// Room for as many as differ. (The engine has 128 at a time.)
const ROOM: usize = 4096;

/// A sampler's record.
pub(super) type Record = [u32; 4];
/// `D3D12_SAMPLER_DESC` as words.
pub(super) type Desc = [u32; 13];

pub(super) struct Samplers {
    numbers: Numbers<Desc>,
    /// Texels an anisotropic sampler takes at least, and whether those that only mix two levels become such ones.
    finer: (u32, bool),
    /// Positive mip-LOD bias offset (`LARP_TEXTURE_SHARPNESS`: `sharp`=0.0, `0.5`=+0.5, `soft`=+1.0) to reduce foliage/fine-pattern shimmer.
    bias_offset: f32,
}

impl Samplers {
    pub(super) fn new() -> Samplers {
        let bias_offset = sharpness_bias();
        if bias_offset != 0.0 {
            tracing::info!("PC renderer: texture sharpness mip-LOD bias offset = {:+.2} (LARP_TEXTURE_SHARPNESS)", bias_offset);
        }
        Samplers { numbers: Numbers::new(ROOM), finer: finer(), bias_offset }
    }

    /// What the engine keeps for the sampler it describes. `None`: there is no room for another one.
    pub(super) fn record(&self, described: &[u32; 27]) -> Option<Record> {
        let d = with_bias(sharpened(plain(described), self.finer), self.bias_offset);
        // SAFETY: 52 bytes of numbers.
        let words = unsafe { (&raw const d).cast::<Desc>().read() };
        Some([TAG, self.numbers.number(&words)?.into(), 0, 0])
    }

    /// What a record says.
    pub(super) fn read(&self, r: &Record) -> Option<&Desc> {
        (r[0] == TAG).then(|| self.numbers.at(r[1] as usize)).flatten()
    }
}

/// `LARP_ANISO`: 16 texels unless it says otherwise (0: as the engine wants it, which is one). `LARP_ANISO_ALL=1`: the others, too.
fn finer() -> (u32, bool) {
    static SAID: OnceLock<(u32, bool)> = OnceLock::new();
    *SAID.get_or_init(|| {
        let var = |name| std::env::var(name).ok();
        let texels = var("LARP_ANISO").and_then(|v| v.trim().parse::<u32>().ok()).map_or(16, |n| n.min(16));
        (texels, var("LARP_ANISO_ALL").is_some_and(|v| v.trim() == "1"))
    })
}

/// Whether secondary LOD bias (`w[12]`, where RAGE9 writes its upscaler's negative mip bias,
/// e.g. `-1.58`..`-2.0`, Darp `acf12ab2` / `AMER v6.1.4` parity) is added to `w[11]`.
/// Enabled by default; `LARP_SECONDARY_BIAS=0` keeps only `w[11]`.
fn secondary_bias_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("LARP_SECONDARY_BIAS").ok().as_deref().map(str::trim),
            Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
        );
        if !on {
            tracing::info!("PC renderer: secondary LOD bias (w[12]) disabled via LARP_SECONDARY_BIAS");
        }
        on
    })
}

/// Combines primary (`w[11]`) and secondary (`w[12]`, `LOD_BIAS_SEC`, signed 1.4 in `[-2.0, 31/16]`)
/// console LOD bias fields, matching `AMER v6.1.4` `larp_gpu::sampler::level_bias`.
pub(crate) fn level_bias(first: f32, second: f32) -> f32 {
    const SECOND: (f32, f32) = (-2.0, 31.0 / 16.0);
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let first = number(first);
    let second = number(second).clamp(SECOND.0, SECOND.1);
    let total = if second == 0.0 { first } else { first + second };
    total.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
}

/// The engine's description as the PC has it. Its words: flags; how it mixes texels when it magnifies and when it shrinks (0 not, 1 four of them,
/// 2 and 3 the same with several samples), levels (0: there is only the first, 1 not, 2 two of them) and depth; what it makes of the texels (0 their mix,
/// 1 the least, 2 the greatest); how it goes on past the edges, three words; the least and the greatest level and what is added to it (decimals);
/// another such (secondary LOD bias for upscaler sharpness); samples; two words on those; the comparison; the colour past the edges, four words; the rest is the console's.
fn plain(w: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    plain_with(w, secondary_bias_enabled())
}

fn plain_with(w: &[u32; 27], with_secondary: bool) -> D3D12_SAMPLER_DESC {
    const COMPARES: std::ops::RangeInclusive<u32> = 2..=7;
    let number = |i: usize| f32::from_bits(w[i]);
    let mixes = |f: u32| u32::from(f == 1 || f == 3);
    let several = w[1] >= 2 || w[2] >= 2;
    // (There the instruction says that it compares, and the sampler only how. Here a sampler that compares is another one.)
    let makes = match w[5] {
        1 => 2,
        2 => 3,
        _ => u32::from(COMPARES.contains(&w[16])),
    };
    let filter = if several { 0x55 } else { mixes(w[2]) << 4 | mixes(w[1]) << 2 | u32::from(w[3] == 2) };
    let past = |i: usize| D3D12_TEXTURE_ADDRESS_MODE(w[i] as i32);
    let bias = if with_secondary { level_bias(number(11), number(12)) } else { number(11) };
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER((makes << 7 | filter) as i32),
        AddressU: past(6),
        AddressV: past(7),
        AddressW: past(8),
        MipLODBias: bias,
        MaxAnisotropy: if several { w[13].clamp(1, 16) } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[16].max(1) as i32),
        BorderColor: [17, 18, 19, 20].map(number),
        MinLOD: number(9),
        MaxLOD: number(if w[3] == 0 { 9 } else { 10 }),
    }
}

/// `LARP_TEXTURE_SHARPNESS`: `sharp` (default, 0.0), `soft` (+1.0, Coroq Soft mode for less foliage shimmer),
/// `off` (+1.5), or any numeric offset in `-2.0..=2.0` (e.g. `0.5`).
fn sharpness_bias() -> f32 {
    static BIAS: OnceLock<f32> = OnceLock::new();
    *BIAS.get_or_init(|| {
        let raw = std::env::var("LARP_TEXTURE_SHARPNESS").ok().unwrap_or_default();
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "sharp" | "default" => 0.0,
            "soft" => 1.0,
            "off" => 1.5,
            other => other.parse::<f32>().ok().filter(|v| v.is_finite()).map_or(0.0, |v| v.clamp(-2.0, 2.0)),
        }
    })
}

/// Applies `bias_offset` only to plain mipmapped linear/anisotropic samplers (never point, comparison, or min/max).
fn with_bias(mut d: D3D12_SAMPLER_DESC, bias_offset: f32) -> D3D12_SAMPLER_DESC {
    if bias_offset == 0.0 {
        return d;
    }
    let filter = d.Filter.0;
    let plain_color = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD;
    let linear_or_aniso = (filter & 0x40 != 0) || (filter & 0x14 != 0);
    if plain_color && linear_or_aniso {
        let base = if d.MipLODBias.is_finite() { d.MipLODBias } else { 0.0 };
        d.MipLODBias = (base + bias_offset).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
    d
}

/// The picture setting of every game on the PC: surfaces seen at a slant are read with up to `texels` samples. (Not where a sampler compares, or takes
/// the least or greatest, or reads one level alone: those are for calculations.)
fn sharpened(mut d: D3D12_SAMPLER_DESC, (texels, all): (u32, bool)) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD;
    let (several, two_levels) = (filter & 0x40 != 0, filter & 0x15 == 0x15);
    if texels >= 2 && looks && (several || two_levels && all) {
        d.Filter = D3D12_FILTER_ANISOTROPIC;
        d.MaxAnisotropy = d.MaxAnisotropy.max(texels).min(16);
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::textures::as_desc;

    fn described(filters: [u32; 3], makes: u32, compares: u32) -> [u32; 27] {
        let mut w = [0; 27];
        w[1..4].copy_from_slice(&filters);
        (w[5], w[16]) = (makes, compares);
        w[6..9].copy_from_slice(&[1, 2, 3]);
        (w[9], w[10], w[11], w[13]) = (0, 8f32.to_bits(), (-0.5f32).to_bits(), 1);
        w[17..21].copy_from_slice(&[1f32, 0.5, 0.25, 1.0].map(f32::to_bits));
        w
    }

    #[test]
    fn a_sampler_is_the_same_on_the_pc() {
        let filter = |filters, makes, compares| plain(&described(filters, makes, compares)).Filter;
        assert_eq!(filter([0, 0, 1], 0, 0), D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!(filter([1, 1, 2], 0, 0), D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([1, 0, 1], 0, 0), D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 4), D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 8), D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT, "always is no comparison");
        assert_eq!(filter([1, 1, 2], 1, 0), D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([0, 0, 1], 2, 0), D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_POINT);
        assert_eq!(filter([3, 3, 2], 0, 0), D3D12_FILTER_ANISOTROPIC);
        let d = plain(&described([3, 3, 2], 0, 0));
        assert_eq!((d.AddressU.0, d.AddressV.0, d.AddressW.0, d.MaxAnisotropy, d.ComparisonFunc.0), (1, 2, 3, 1, 1));
        assert_eq!((d.MipLODBias, d.MinLOD, d.MaxLOD, d.BorderColor), (-0.5, 0.0, 8.0, [1.0, 0.5, 0.25, 1.0]));
        assert_eq!(plain(&described([1, 1, 0], 0, 0)).MaxLOD, 0.0, "only the first level");
    }

    #[test]
    fn slanted_surfaces_are_read_with_more_texels() {
        let of = |filters, makes, compares, finer| {
            let d = sharpened(plain(&described(filters, makes, compares)), finer);
            (d.Filter, d.MaxAnisotropy)
        };
        assert_eq!(of([3, 3, 2], 0, 0, (16, false)), (D3D12_FILTER_ANISOTROPIC, 16));
        assert_eq!(of([3, 3, 2], 0, 0, (0, false)), (D3D12_FILTER_ANISOTROPIC, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (16, false)), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 8));
        assert_eq!(of([1, 1, 2], 0, 4, (8, true)), (D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([3, 3, 2], 2, 0, (8, true)), (D3D12_FILTER_MAXIMUM_ANISOTROPIC, 1));
        assert_eq!(of([3, 3, 0], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 1), "one level");
    }

    #[test]
    fn a_record_says_which_sampler_it_is() {
        let all = Samplers { numbers: Numbers::new(2), finer: (16, false), bias_offset: 0.0 };
        let (a, b) = (described([1, 1, 2], 0, 0), described([0, 0, 1], 0, 0));
        let (first, second) = (all.record(&a).unwrap(), all.record(&b).unwrap());
        assert_ne!(first, second);
        assert_eq!(all.record(&a), Some(first));
        let d: D3D12_SAMPLER_DESC = as_desc(all.read(&second).unwrap());
        assert_eq!((d.Filter, d.MaxLOD), (D3D12_FILTER_MIN_MAG_MIP_POINT, 8.0));
        assert!(all.record(&described([3, 3, 2], 0, 0)).is_none(), "there is no room");
        assert!(all.read(&[0; 4]).is_none() && all.read(&[TAG, 7, 0, 0]).is_none());
    }

    #[test]
    fn secondary_bias_reaches_host_sampler_and_preserves_negative_zero() {
        let with_biases = |first: f32, second: f32| {
            let mut w = described([3, 3, 2], 0, 0);
            w[11] = first.to_bits();
            w[12] = second.to_bits();
            w
        };
        assert_eq!(plain_with(&with_biases(0.0, -2.0), true).MipLODBias, -2.0);
        assert_eq!(plain_with(&with_biases(0.0, -1.585), true).MipLODBias, -1.585);
        assert_eq!(plain_with(&with_biases(0.5, -1.5), true).MipLODBias, -1.0);
        assert_eq!(plain_with(&with_biases(0.25, 0.0), true).MipLODBias, 0.25);
        assert_eq!(plain_with(&with_biases(-0.0, 0.0), true).MipLODBias.to_bits(), (-0.0f32).to_bits());
        assert_eq!(plain_with(&with_biases(0.0, -1.585), false).MipLODBias, 0.0);
        assert_eq!(level_bias(0.0, -10.0), -2.0);
        assert_eq!(level_bias(0.0, 10.0), 31.0 / 16.0);
        assert_eq!(level_bias(f32::NAN, f32::INFINITY), 0.0);
    }
}
