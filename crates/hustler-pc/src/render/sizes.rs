//! How much of its memory the engine needs for a buffer or a texture (`docs/PC_RENDER.md`, "The device").
//!
//! It asks before it makes one, keeps the answer in tables of its own and checks what it loads against them. So the answers are the console's,
//! with its files' way to lay out a texture, although nothing of one the card draws into ever lies there. Descriptions are
//! `D3D12_RESOURCE_DESC` as words.
use larp_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};

use super::decode;

const BUFFER: u32 = 1;
const VOLUME: u32 = 4;
const PAGE: u64 = 64 << 10;

/// What is needed, and what its address has to be a multiple of.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Size {
    pub(super) bytes: u64,
    pub(super) step: u64,
}

/// The answer for what nobody knows.
pub(super) const UNKNOWN: Size = Size { bytes: u64::MAX, step: 0 };

/// Bytes of a texel, or of a block of four by four, of any format there is on the console.
fn unit(format: u32) -> u64 {
    match format {
        // Depth of 16 bits with a stencil: two planes. Pairs of texels that share two channels. Two channels of four bits. Ten bits and a sign.
        118..=120 => 3,
        68 | 69 => 2,
        190 => 1,
        189 | 191 => 4,
        f => decode::unit(f).into(),
    }
}

/// How the console lays the texture out in its memory, all planes of it.
fn laid(words: &[u32; 14]) -> Option<Texture> {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    let dimension = match words[0] {
        2 => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        VOLUME => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match words[11] {
        0 if dimension == Dimension::Tex1d => Swizzle::LINEAR,
        0 if words[12] & DEPTH != 0 => Swizzle::SW_64KB_Z_X,
        0 if words[12] & TARGET != 0 => Swizzle::SW_64KB_R_X,
        0 => Swizzle::SW_4KB_S,
        1 => Swizzle::LINEAR,
        w if w & !0xff == 0x100 => Swizzle(w & 0xff),
        _ => return None,
    };
    let of = TextureDesc {
        dimension,
        width: (words[5] == 0).then_some(words[4])?,
        height: words[6],
        depth_or_array: words[7] & 0xffff,
        mips: words[7] >> 16,
        format: words[8],
        samples: words[9].max(1),
        swizzle,
    };
    Texture::new(&of).ok()
}

/// All levels, slices and samples of a texture one behind the other: what is said of formats whose layout nobody knows.
fn packed(words: &[u32; 14]) -> Option<u64> {
    let (width, height) = (u64::from(words[4]) | u64::from(words[5]) << 32, u64::from(words[6]));
    let deep = u64::from(words[7] & 0xffff);
    let (depth, slices) = if words[0] == VOLUME { (deep, 1) } else { (1, deep) };
    let levels = match words[7] >> 16 {
        0 => 64 - width.max(height).max(depth).max(1).leading_zeros(),
        n => n,
    };
    let (unit, block) = (unit(words[8]), if decode::compressed(words[8]) { 4 } else { 1 });
    let mut all = 0u64;
    for level in 0..levels.min(64) {
        let of = |n: u64| (n >> level).max(1);
        let texels = of(width).div_ceil(block).checked_mul(of(height).div_ceil(block))?.checked_mul(of(depth))?;
        all = all.checked_add(texels.checked_mul(unit)?)?;
    }
    all.checked_mul(slices)?.checked_mul(words[9].max(1).into())
}

/// What a buffer or texture of this description takes.
pub(super) fn of(words: &[u32; 14]) -> Option<Size> {
    let asked = u64::from(words[2]) | u64::from(words[3]) << 32;
    let (bytes, step, whole) = if words[0] == BUFFER {
        (u64::from(words[4]) | u64::from(words[5]) << 32, asked.max(PAGE), PAGE)
    } else if let Some(t) = laid(words) {
        let step = asked.max(t.alignment);
        (t.size, step, step)
    } else {
        (packed(words)?, asked.max(if words[9] > 1 { 4 << 20 } else { PAGE }), PAGE)
    };
    (bytes > 0 && step.is_power_of_two()).then_some(Size { bytes: bytes.checked_next_multiple_of(whole)?, step })
}

/// Where things of these descriptions lie one behind the other (`each`: which, where, its size), and what all of them take.
pub(super) fn in_a_row<'a>(all: impl Iterator<Item = &'a [u32; 14]>, mut each: impl FnMut(usize, u64, Size)) -> Size {
    let mut total = Size { bytes: 0, step: PAGE };
    for (i, words) in all.enumerate() {
        let Some(one) = of(words) else {
            tracing::warn!("PC renderer: nobody knows how large this is: {words:x?}");
            each(i, u64::MAX, UNKNOWN);
            return UNKNOWN;
        };
        let at = total.bytes.next_multiple_of(one.step);
        each(i, at, one);
        total = Size { bytes: at + one.bytes, step: total.step.max(one.step) };
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(kind: u32, [width, height, deep]: [u32; 3], mips: u32, format: u32, samples: u32, laid: u32, flags: u32) -> [u32; 14] {
        [kind, 0, 0, 0, width, 0, height, deep | mips << 16, format, samples, 0, laid, flags, 0]
    }

    #[test]
    fn buffers_and_textures_take_what_they_take_on_the_console() {
        let size = |bytes, step| Some(Size { bytes, step });
        let mut buffer = [0u32; 14];
        (buffer[0], buffer[4]) = (1, 100_000);
        assert_eq!(of(&buffer), size(128 << 10, 64 << 10));
        buffer[2] = 2 << 20;
        assert_eq!(of(&buffer), size(128 << 10, 2 << 20));
        buffer[4] = 0;
        assert_eq!(of(&buffer), None, "nothing");
        // In rows of 256 bytes; in tiles of 4 KiB; a target's and a depth's in tiles of 64 KiB, the depth with its stencil behind it.
        assert_eq!(of(&texture(3, [100, 10, 1], 1, 28, 1, 1, 0)), size(5120, 256));
        assert_eq!(of(&texture(3, [64, 64, 1], 1, 28, 1, 0, 0)), size(16 << 10, 4 << 10));
        assert_eq!(of(&texture(3, [1920, 1080, 1], 1, 28, 1, 0, 1)), size(15 * 9 * (64 << 10), 64 << 10));
        assert_eq!(of(&texture(3, [1024, 1024, 1], 1, 20, 1, 0, 2)), size((4 << 20) + (1 << 20), 64 << 10));
        assert_eq!(of(&texture(3, [1024, 1024, 1], 1, 118, 1, 0, 2)), size((2 << 20) + (1 << 20), 64 << 10));
        // More was asked for.
        let mut far = texture(3, [64, 64, 1], 1, 28, 1, 0, 0);
        far[2] = 64 << 10;
        assert_eq!(of(&far), size(64 << 10, 64 << 10));
        // The layout named by its number is the one the engine's files have.
        let named = |kind: u32| of(&texture(3, [256, 256, 1], 9, 98, 1, 0x100 | kind, 0)).unwrap();
        assert_eq!((named(5).step, named(9).step), (4 << 10, 64 << 10));
        // A format without a layout: packed. Twelve bytes a texel, two levels, six slices.
        assert_eq!(of(&texture(3, [100, 100, 6], 2, 6, 1, 0, 0)), size(((10_000 + 2_500) * 12 * 6u64).next_multiple_of(64 << 10), 64 << 10));
        assert_eq!(of(&texture(3, [64, 64, 1], 1, 28, 1, 7, 0)), size(64 << 10, 64 << 10), "a layout nobody has");
    }

    #[test]
    fn things_lie_one_behind_the_other() {
        let (small, large) = (texture(3, [64, 64, 1], 1, 28, 1, 0, 0), texture(3, [256, 256, 1], 1, 28, 1, 0, 1));
        let mut seen = Vec::new();
        let all = in_a_row([small, large, small].iter(), |i, at, s| seen.push((i, at >> 10, s.bytes >> 10)));
        assert_eq!((all.bytes >> 10, all.step >> 10, seen), (336, 64, vec![(0, 0, 16), (1, 64, 256), (2, 320, 16)]));
        let mut nobodys = small;
        nobodys[8] = 200;
        assert_eq!(in_a_row([small, nobodys, small].iter(), |_, _, _| {}), UNKNOWN);
        assert_eq!(in_a_row([].iter(), |_, _, _| {}), Size { bytes: 0, step: 64 << 10 });
    }
}
