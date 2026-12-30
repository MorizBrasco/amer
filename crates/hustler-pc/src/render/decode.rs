//! What a view the title described is on the card: pure arithmetic over the description's words, no device and no lookups.
//!
//! The words are D3D12's own (`D3D12_SHADER_RESOURCE_VIEW_DESC`, `D3D12_UNORDERED_ACCESS_VIEW_DESC`), as the engine fills them for the
//! console. What differs on the PC: a raw view begins on 16 bytes (the programs add what the title's begins behind that, t253), there are no
//! structured views in the finished programs (raw ones, with the entry's size in t255), and some formats are the console's.

/// `D3D12_SRV_DIMENSION_BUFFER` and `D3D12_UAV_DIMENSION_BUFFER`.
pub(crate) const BUFFER: u32 = 1;
const R32_TYPELESS: u32 = 39;
/// The longest raw and typed views (dwords and texels).
const RAW_DWORDS: u64 = 0x7fff_0000 / 4;
const TEXELS: u64 = 1 << 27;
/// t255: the view's texels are whole numbers, with a sign.
const INTEGER: u32 = 1 << 31;
const SIGNED: u32 = 1 << 30;
/// Bytes a typed view shows past its last element, as on the console (whose buffers end on whole pages; the sky's tile lists read there).
const SLACK: u64 = 4096;

/// Bytes of a texel, for the formats buffers are read in (0: none of them).
pub(crate) fn texel_bytes(format: u32) -> u32 {
    match format {
        1..=4 => 16,
        5..=8 => 12,
        9..=22 => 8,
        23..=47 | 67 | 87..=93 | 116..=120 => 4,
        48..=59 | 85 | 86 | 115 => 2,
        60..=65 => 1,
        _ => 0,
    }
}

/// Whether a format's texels come in blocks of 4 by 4.
pub(crate) fn compressed(format: u32) -> bool {
    matches!(format, 70..=84 | 94..=99)
}

/// Bytes of what a copy of texels moves at a time: a texel, or a block of a compressed format (0: unknown).
pub(crate) fn unit(format: u32) -> u32 {
    match format {
        70..=72 | 79..=81 => 8,
        73..=78 | 82..=84 | 94..=99 => 16,
        f => texel_bytes(f),
    }
}

/// A console format as the PC has it.
pub(crate) fn pc_format(format: u32) -> u32 {
    match format {
        // Depth with a stencil plane, three ways to read it (`formats.rs` says why these).
        118 => 20,
        119 => 21,
        120 => 22,
        f => f,
    }
}

/// The typeless format of a family (itself for a format alone).
pub(crate) fn family(format: u32) -> u32 {
    const FAMILIES: [(u32, u32); 22] = [
        (1, 4),
        (5, 8),
        (9, 14),
        (15, 18),
        (19, 22),
        (23, 25),
        (27, 32),
        (33, 38),
        (39, 43),
        (44, 47),
        (48, 52),
        (53, 59),
        (60, 65),
        (70, 72),
        (73, 75),
        (76, 78),
        (79, 81),
        (82, 84),
        (90, 91),
        (92, 93),
        (94, 96),
        (97, 99),
    ];
    match format {
        87 => 90,
        88 => 92,
        f => FAMILIES.iter().find(|&&(first, last)| (first..=last).contains(&f)).map_or(f, |&(first, _)| first),
    }
}

/// The formats of a family that say how the bits are read, but for depth's own (20, 40, 45, 55: no view of a colour texture has them).
pub(crate) fn members(format: u32) -> impl Iterator<Item = u32> {
    let f = family(format);
    (1..=99u32).filter(move |&m| m != f && family(m) == f && !matches!(m, 20 | 40 | 45 | 55))
}

/// The format says how wide its channels are and not what they hold.
pub(crate) fn typeless(format: u32) -> bool {
    family(format) == format && members(format).next().is_some()
}

/// Typeless formats of 32-bit channels as buffers are read in them: every program reads its typed buffers as decimals, and 32 bits a channel
/// arrive as they are whatever the number format.
fn as_float(format: u32) -> u32 {
    match format {
        1 => 2,
        5 => 6,
        15 => 16,
        39 => 41,
        f => f,
    }
}

fn number_kind(format: u32) -> u32 {
    match format {
        3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => INTEGER,
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => INTEGER | SIGNED,
        _ => 0,
    }
}

/// How a buffer view reads its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// Bytes by offset.
    Raw,
    /// Texels of a format.
    Typed { format: u32, texel: u32 },
}

/// A buffer view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferView {
    pub(crate) unordered: bool,
    pub(crate) form: Form,
    /// The title address of the first byte the card's view shows (a raw view's: on 16 bytes).
    pub(crate) address: u64,
    /// Dwords of a raw view, texels of a typed one.
    pub(crate) count: u32,
    /// How far the title's view begins behind `address` (0, 4, 8 or 12; a raw view's).
    pub(crate) shift: u32,
    /// The slot's word in t255: an entry's bytes (1 for the title's own raw views) and what its numbers are.
    pub(crate) stride: u32,
}

impl BufferView {
    /// The bytes of them that are the title's view (a typed one shows some more).
    pub(crate) fn own_bytes(&self) -> u64 {
        match self.form {
            Form::Raw => self.bytes(),
            Form::Typed { texel, .. } => self.bytes().saturating_sub(SLACK / u64::from(texel) * u64::from(texel)).max(u64::from(texel)),
        }
    }
    /// The bytes the card may read or write through it.
    pub(crate) fn bytes(&self) -> u64 {
        u64::from(self.count)
            * match self.form {
                Form::Raw => 4,
                Form::Typed { texel, .. } => u64::from(texel),
            }
    }
}

/// Why a view stays null.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Why {
    /// Nothing is described there.
    Nothing,
    /// The view shows no entries.
    Empty,
    /// It is a texture's.
    Texture,
    /// A format buffers are not read in.
    Format,
    /// The bytes do not lie on four.
    OffFour,
}

/// The view `words` describe of the memory at `memory`.
pub(crate) fn buffer(words: &[u32; 10], unordered: bool, memory: u64) -> Result<BufferView, Why> {
    let at = if unordered { 2 } else { 4 };
    let first = u64::from(words[at]) | u64::from(words[at + 1]) << 32;
    let (count, stride) = (u64::from(words[at + 2]), words[at + 3]);
    let raw = words[8] & 1 != 0;
    let format = pc_format(words[0]);
    if memory == 0 {
        return Err(Why::Nothing);
    }
    if words[1] != BUFFER {
        return Err(Why::Texture);
    }
    if count == 0 {
        return Err(Why::Empty);
    }
    let title_raw = format == R32_TYPELESS && raw;
    let untyped = if title_raw {
        4
    } else if format == 0 {
        stride
    } else {
        0
    };
    if untyped != 0 {
        let start = memory + first * u64::from(untyped);
        let bytes = count * u64::from(untyped);
        if start % 4 != 0 {
            return Err(Why::OffFour);
        }
        let shift = (start % 16) as u32;
        return Ok(BufferView {
            unordered,
            form: Form::Raw,
            address: start - u64::from(shift),
            count: (u64::from(shift) + bytes).div_ceil(4).min(RAW_DWORDS) as u32,
            shift,
            stride: if title_raw { 1 } else { stride },
        });
    }
    let format = as_float(format);
    let texel = texel_bytes(format);
    if texel == 0 {
        return Err(Why::Format);
    }
    let start = memory + first * u64::from(texel);
    Ok(BufferView {
        unordered,
        form: Form::Typed { format, texel },
        address: start,
        count: (count + SLACK / u64::from(texel)).min(TEXELS) as u32,
        shift: 0,
        stride: texel | number_kind(format),
    })
}

/// The levels, slices and plane a texture view names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub(crate) first_mip: u32,
    pub(crate) mips: u32,
    pub(crate) first_slice: u32,
    pub(crate) slices: u32,
    pub(crate) plane: u32,
}

/// The part of a texture (`mips` levels, `depth` slices, or a volume's depth) a view's words name; `None`: a level or slice it does not
/// have. `volume`: the texture has three dimensions.
pub(crate) fn part(words: &[u32; 10], unordered: bool, mips: u32, depth: u32, volume: bool) -> Option<Part> {
    let (mips, depth) = (mips.max(1), depth.max(1));
    let within = |first: u32, count: u32, of: u32| -> Option<u32> {
        let n = if count == u32::MAX { of.checked_sub(first)? } else { count };
        (n > 0 && first < of && n <= of - first).then_some(n)
    };
    let all = if volume { 1 } else { depth };
    let p = |first_mip, mips, first_slice, slices, plane| Part { first_mip, mips, first_slice, slices, plane };
    let w = words;
    if unordered {
        let mip = w[2];
        if mip >= mips && w[1] != BUFFER {
            return None;
        }
        return Some(match w[1] {
            // One dimension; two (word 3: the plane).
            2 => p(mip, 1, 0, 1, 0),
            4 => p(mip, 1, 0, 1, w[3]),
            // Their arrays.
            3 => p(mip, 1, w[3], within(w[3], w[4], depth)?, 0),
            5 => p(mip, 1, w[3], within(w[3], w[4], depth)?, w[5]),
            // Three: slices of the level.
            8 => {
                within(w[3], w[4], (depth >> mip.min(31)).max(1))?;
                p(mip, 1, 0, 1, 0)
            }
            // Two, multisampled, and its array.
            6 => p(0, 1, 0, 1, 0),
            7 => p(0, 1, w[2], within(w[2], w[3], depth)?, 0),
            _ => return None,
        });
    }
    Some(match w[1] {
        2 => p(w[4], within(w[4], w[5], mips)?, 0, 1, 0),
        3 => p(w[4], within(w[4], w[5], mips)?, w[6], within(w[6], w[7], depth)?, 0),
        // (Word 6: the plane, word 7: the least level, a float.)
        4 => p(w[4], within(w[4], w[5], mips)?, 0, 1, w[6]),
        5 => p(w[4], within(w[4], w[5], mips)?, w[6], within(w[6], w[7], depth)?, w[8]),
        6 => p(0, 1, 0, 1, 0),
        7 => p(0, 1, w[4], within(w[4], w[5], depth)?, 0),
        8 => p(w[4], within(w[4], w[5], mips)?, 0, 1, 0),
        9 => p(w[4], within(w[4], w[5], mips)?, 0, all.min(6), 0),
        10 => p(w[4], within(w[4], w[5], mips)?, w[6], within(w[6], w[7].checked_mul(6)?, depth)?, 0),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srv(format: u32, first: u64, count: u32, stride: u32, flags: u32) -> [u32; 10] {
        [format, BUFFER, 0x1688, 0, first as u32, (first >> 32) as u32, count, stride, flags, 0]
    }
    fn uav(format: u32, first: u64, count: u32, stride: u32, flags: u32) -> [u32; 10] {
        [format, BUFFER, first as u32, (first >> 32) as u32, count, stride, 0, 0, flags, 0]
    }

    #[test]
    fn the_words_are_the_apis_own_layout() {
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: 40 bytes of plain words in the layout under test.
        unsafe {
            let d: D3D12_SHADER_RESOURCE_VIEW_DESC = std::mem::transmute(srv(41, 0x1_0000_0002, 9, 12, 1));
            assert_eq!((d.Format.0, d.ViewDimension.0, d.Shader4ComponentMapping), (41, 1, 0x1688));
            let b = d.Anonymous.Buffer;
            assert_eq!((b.FirstElement, b.NumElements, b.StructureByteStride, b.Flags.0), (0x1_0000_0002, 9, 12, 1));
            let d: D3D12_UNORDERED_ACCESS_VIEW_DESC = std::mem::transmute(uav(41, 0x1_0000_0002, 9, 12, 1));
            let b = d.Anonymous.Buffer;
            assert_eq!((b.FirstElement, b.NumElements, b.StructureByteStride, b.CounterOffsetInBytes, b.Flags.0), (0x1_0000_0002, 9, 12, 0, 1));
        }
    }

    #[test]
    fn a_structured_view_is_raw_from_sixteen_bytes_with_its_shift_and_stride() {
        let v = buffer(&srv(0, 3, 10, 20, 0), false, 0x1000).unwrap();
        // 0x1000 + 60 = 0x103c: 12 behind 0x1030; 200 bytes and the 12 before them.
        assert_eq!(v, BufferView { unordered: false, form: Form::Raw, address: 0x1030, count: 53, shift: 12, stride: 20 });
        assert_eq!(v.bytes(), 212);
        let v = buffer(&uav(39, 1, 5, 0, 1), true, 0x2000).unwrap();
        assert_eq!((v.address, v.count, v.shift, v.stride, v.unordered), (0x2000, 6, 4, 1, true));
        assert_eq!(buffer(&srv(0, 0, 4, 20, 0), false, 0x1002), Err(Why::OffFour));
        assert_eq!(buffer(&srv(0, 0, 0, 20, 0), false, 0x1000), Err(Why::Empty));
        assert_eq!(buffer(&srv(0, 0, 4, 20, 0), false, 0), Err(Why::Nothing));
        // The whole arena as one view: cut to what a view may hold.
        assert_eq!(buffer(&srv(39, 0, u32::MAX, 0, 1), false, 0x1000).unwrap().count, 0x7fff_0000 / 4);
    }

    #[test]
    fn a_typed_view_keeps_its_format_and_says_what_its_numbers_are() {
        let v = buffer(&srv(42, 2, 100, 0, 0), false, 0x1000).unwrap();
        assert_eq!((v.form, v.address, v.stride), (Form::Typed { format: 42, texel: 4 }, 0x1008, 4 | INTEGER));
        assert_eq!(v.count, 100 + 1024);
        let v = buffer(&srv(59, 0, 1, 0, 0), false, 0x1000).unwrap();
        assert_eq!((v.form, v.stride), (Form::Typed { format: 59, texel: 2 }, 2 | INTEGER | SIGNED));
        // Typeless texels of 32-bit channels are read as decimals (the bits are the same).
        assert_eq!(buffer(&srv(1, 0, 1, 0, 0), false, 0x1000).unwrap().form, Form::Typed { format: 2, texel: 16 });
        assert_eq!(buffer(&srv(71, 0, 1, 0, 0), false, 0x1000), Err(Why::Format));
    }

    #[test]
    fn a_part_names_only_levels_and_slices_that_are_there() {
        // Two dimensions, all levels from 1 on; the plane.
        assert_eq!(part(&[28, 4, 0, 0, 1, u32::MAX, 1, 0, 0, 0], false, 5, 1, false), Some(Part { first_mip: 1, mips: 4, first_slice: 0, slices: 1, plane: 1 }));
        assert_eq!(part(&[28, 4, 0, 0, 5, 1, 0, 0, 0, 0], false, 5, 1, false), None);
        // An array of two dimensions: slices 2 and 3 of 4.
        assert_eq!(part(&[28, 5, 0, 0, 0, 1, 2, 2, 0, 0], false, 1, 4, false), Some(Part { first_mip: 0, mips: 1, first_slice: 2, slices: 2, plane: 0 }));
        assert_eq!(part(&[28, 5, 0, 0, 0, 1, 3, 2, 0, 0], false, 1, 4, false), None);
        // A cube, and an array of cubes: six slices each.
        assert_eq!(part(&[28, 9, 0, 0, 0, 3, 0, 0, 0, 0], false, 3, 6, false).unwrap().slices, 6);
        assert_eq!(part(&[28, 10, 0, 0, 0, 1, 6, 1, 0, 0], false, 1, 12, false), Some(Part { first_mip: 0, mips: 1, first_slice: 6, slices: 6, plane: 0 }));
        // Shaders write a level of a volume: its slices are counted at that level.
        assert_eq!(part(&[28, 8, 2, 0, 16, 0, 0, 0, 0, 0], true, 4, 64, true).map(|p| p.first_mip), Some(2));
        assert_eq!(part(&[28, 8, 2, 0, 17, 0, 0, 0, 0, 0], true, 4, 64, true), None);
        assert_eq!(part(&[28, 4, 4, 0, 0, 0, 0, 0, 0, 0], true, 4, 1, false), None);
    }

    #[test]
    fn families_hold_together() {
        assert_eq!(family(29), 27);
        assert_eq!(members(28).collect::<Vec<_>>(), [28, 29, 30, 31, 32]);
        assert_eq!(members(42).collect::<Vec<_>>(), [41, 42, 43]);
        assert_eq!((family(87), family(91), family(67), family(26)), (90, 90, 67, 26));
        assert!([1, 27, 39, 44, 53, 90].iter().all(|&f| typeless(f)));
        assert!([2, 26, 28, 41, 67, 86, 87, 115].iter().all(|&f| !typeless(f)));
        assert!(members(87).any(|m| m == 87) && members(87).any(|m| m == 91));
        assert_eq!((texel_bytes(6), texel_bytes(10), texel_bytes(61), texel_bytes(98)), (12, 8, 1, 0));
    }
}
