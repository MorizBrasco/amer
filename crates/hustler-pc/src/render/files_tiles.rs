//! How a texture of the game's files lies in its bytes, and in rows the card copies from (`docs/PC_RENDER.md`, "The files' textures").
//!
//! In the files a level is cut into tiles, small ones inside big ones, so that neighbours in the picture are neighbours in memory. The levels of
//! a slice follow each other from the coarsest to the finest; the coarsest share one tile. So the levels from one on are the beginning of the
//! whole texture's bytes, and that is what a read brings: a beginning, or a stretch of it with levels the texture did not have so far.

use larp_formats::texture::{Dimension, Layout, Swizzle, Texture, TextureDesc};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

/// A description of the title's (`D3D12_RESOURCE_DESC` in words) without its padding.
pub(super) type Key = [u32; 14];

/// What two descriptions of the same texture have in common.
pub(super) fn key(desc: &[u32; 14]) -> Key {
    let mut k = *desc;
    (k[1], k[13]) = (0, 0);
    k
}

/// How a texture of this description lies in the title's memory, all of its levels. `None`: as nothing in the files does.
pub(super) fn layout(key: &Key) -> Option<Layout> {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    let dimension = match D3D12_RESOURCE_DIMENSION(key[0] as i32) {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => Dimension::Tex1d,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => Dimension::Tex2d,
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match key[11] {
        0 if dimension == Dimension::Tex1d => Swizzle::LINEAR,
        0 if key[12] & DEPTH != 0 => Swizzle::SW_64KB_Z_X,
        0 if key[12] & TARGET != 0 => Swizzle::SW_64KB_R_X,
        0 => Swizzle::SW_4KB_S,
        1 => Swizzle::LINEAR,
        l if l & !0xff == 0x100 => Swizzle(l & 0xff),
        _ => return None,
    };
    let texture = Texture::new(&TextureDesc {
        dimension,
        width: if key[5] == 0 { key[4] } else { return None },
        height: key[6],
        depth_or_array: key[7] & 0xffff,
        mips: key[7] >> 16,
        format: key[8],
        samples: key[9].max(1),
        swizzle,
    });
    let layout = texture.ok()?.planes.into_iter().next()?.layout;
    // (Those that are mixed by the texture's place are the title's own targets.)
    (!swizzle.xor() && layout.desc.mips > 0 && layout.desc.samples == 1).then_some(layout)
}

/// How the levels from `first` on lie as a texture of their own, which is how the engine describes some of its cubes.
pub(super) fn from_level(key: &Key, first: u32) -> Option<Layout> {
    let mut k = *key;
    let width = (u64::from(k[5]) << 32 | u64::from(k[4])) >> first.min(63);
    (k[4], k[5]) = (width as u32, (width >> 32) as u32);
    k[6] >>= first.min(31);
    k[7] = k[7] & 0xffff | (k[7] >> 16).checked_sub(first)? << 16;
    layout(&k)
}

pub(super) fn volume(layout: &Layout) -> bool {
    layout.desc.dimension == Dimension::Tex3d
}

/// How many pieces a level has: its slices. (A volume's level is one.)
pub(super) fn slices(layout: &Layout) -> u32 {
    if volume(layout) { 1 } else { layout.slices }
}

/// Where a level of a slice lies in the texture's bytes: from, to.
pub(super) fn place(layout: &Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let from = u64::from(slice) * layout.slice_size + m.offset;
    let bytes = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (from, from + bytes)
}

/// A level's rows, one below the other, and its depth slices.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rows {
    /// Bytes from one row to the next, bytes of a row that are the texture's, and how many rows there are (of blocks where the format has them).
    pub(super) pitch: u32,
    pub(super) row: u32,
    pub(super) rows: u32,
    pub(super) depth: u32,
    /// Texels, of whole blocks.
    width: u32,
    height: u32,
}

impl Rows {
    /// Of level `level`, each row beginning on a multiple of `align` bytes.
    pub(super) fn of(layout: &Layout, level: u32, align: u32) -> Rows {
        let m = &layout.mips[level as usize];
        let row = m.width * layout.desc.element_bytes;
        let block = layout.desc.block.max(1);
        Rows { pitch: row.next_multiple_of(align), row, rows: m.height, depth: m.depth.max(1), width: m.width * block, height: m.height * block }
    }
    pub(super) fn bytes(&self) -> u64 {
        u64::from(self.pitch) * u64::from(self.rows) * u64::from(self.depth)
    }
    /// The same for the card, from byte `at` of a buffer on.
    pub(super) fn footprint(&self, format: DXGI_FORMAT, at: u64) -> D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: self.width, Height: self.height, Depth: self.depth, RowPitch: self.pitch };
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: at, Footprint: footprint }
    }
}

/// Bytes of a read.
#[derive(Clone, Copy)]
pub(super) struct Read<'a> {
    pub(super) bytes: &'a [u8],
    /// Where in the bytes of the texture they begin.
    pub(super) offset: u64,
    /// How those lie, and the texture's level that is the first one there.
    pub(super) image: &'a Layout,
    pub(super) shift: u32,
}

impl Read<'_> {
    fn whole(&self) -> bool {
        self.offset == 0 && self.bytes.len() as u64 >= self.image.size
    }

    /// Of levels `new` (from, up to), the pieces (level, slice) that lie whole in the read; and whether that is not as it should be: one lies in it
    /// only partly, or none at all.
    pub(super) fn pieces(&self, new: (u32, u32)) -> (Vec<(u32, u32)>, bool) {
        let l = self.image;
        let whole = self.whole();
        // (Slices that share their tiles are taken together or not at all.)
        if !whole && (l.thick || volume(l)) {
            return (Vec::new(), true);
        }
        let end = self.offset + self.bytes.len() as u64;
        let (mut all, mut partly) = (Vec::new(), false);
        for level in new.0.max(self.shift)..new.1.min(l.desc.mips + self.shift) {
            for slice in 0..slices(l) {
                let (from, to) = place(l, level - self.shift, slice);
                if whole || from >= self.offset && to <= end {
                    all.push((level, slice));
                } else {
                    partly |= from < end && to > self.offset;
                }
            }
        }
        let none = all.is_empty();
        (all, partly || none)
    }

    /// Lays pieces out in rows: each at its place in `to`. Which of them could be.
    pub(super) fn lay(&self, pieces: &[(u32, u32)], rows: &[(u64, Rows)], to: &mut [u8]) -> Vec<bool> {
        let whole = self.whole();
        // Of a part of the bytes, one slice at a time as if there were no other: its levels where they lie in this part.
        let mut cut: Option<(u32, Layout)> = None;
        let mut lay = |&(level, slice): &(u32, u32), &(at, r): &(u64, Rows)| -> Result<(), String> {
            let own = level - self.shift;
            let (layout, slice) = if whole {
                (self.image, slice)
            } else {
                if cut.as_ref().is_none_or(|(of, _)| *of != slice) {
                    let mut l = self.image.clone();
                    (l.slices, l.slice_size, l.size) = (1, self.bytes.len() as u64, self.bytes.len() as u64);
                    for (n, m) in l.mips.iter_mut().enumerate() {
                        let here = pieces.contains(&(n as u32 + self.shift, slice));
                        m.offset = if here { place(self.image, n as u32, slice).0 - self.offset } else { 0 };
                    }
                    cut = Some((slice, l));
                }
                (&cut.as_ref().expect("just made").1, 0)
            };
            let to = to.get_mut(at as usize..(at + r.bytes()) as usize).ok_or("no room")?;
            layout.detile(self.bytes, own, slice, to, r.pitch as usize, r.pitch as usize * r.rows as usize).map_err(|e| format!("{e:?}"))
        };
        pieces.iter().zip(rows).map(|(p, r)| lay(p, r).is_ok()).collect()
    }
}

#[cfg(test)]
pub(in super::super) mod tests {
    use super::*;

    /// A description of a texture of the files' kind: `slices` or its depth, in 64 KiB tiles.
    pub(in super::super) fn described(dimension: u32, width: u32, height: u32, slices: u32, mips: u32, format: u32) -> Key {
        [dimension, 0, 0, 0, width, 0, height, slices | mips << 16, format, 1, 0, 0x100 | Swizzle::SW_64KB_S.0, 0, 0]
    }

    /// The bytes of a texture in which every byte says where in the picture it is, and those of each piece in rows without gaps.
    pub(in super::super) fn painted(l: &Layout, seed: u32) -> (Vec<u8>, std::collections::BTreeMap<(u32, u32), Vec<u8>>) {
        let mut tiled = vec![0u8; l.size as usize];
        let mut pieces = std::collections::BTreeMap::new();
        for level in 0..l.desc.mips {
            for slice in 0..slices(l) {
                let r = Rows::of(l, level, 1);
                let mut state = seed ^ level << 24 ^ slice << 16 ^ 0x9e37_79b9;
                let rows: Vec<u8> = (0..r.bytes())
                    .map(|_| {
                        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (state >> 24) as u8
                    })
                    .collect();
                l.tile(&mut tiled, level, slice, &rows, r.pitch as usize, r.pitch as usize * r.rows as usize).expect("tiled");
                pieces.insert((level, slice), rows);
            }
        }
        (tiled, pieces)
    }

    fn laid(read: &Read<'_>, pieces: &[(u32, u32)], align: u32) -> Vec<Vec<u8>> {
        let mut at = 0;
        let rows: Vec<(u64, Rows)> = pieces
            .iter()
            .map(|&(level, _)| {
                let r = Rows::of(read.image, level - read.shift, align);
                at += r.bytes();
                (at - r.bytes(), r)
            })
            .collect();
        let mut to = vec![0xeeu8; at as usize];
        assert!(read.lay(pieces, &rows, &mut to).iter().all(|&ok| ok));
        rows.iter()
            .map(|(at, r)| (0..r.rows * r.depth).flat_map(|n| to[(*at + u64::from(n * r.pitch)) as usize..][..r.row as usize].to_vec()).collect())
            .collect()
    }

    #[test]
    fn a_read_of_everything_gives_every_piece_back() {
        // Blocks of 16 and 8 bytes, single texels, an array, a cube, a volume, one dimension.
        for (n, k) in [
            described(3, 512, 256, 1, 10, 98),
            described(3, 256, 256, 3, 9, 71),
            described(3, 60, 36, 1, 1, 28),
            described(3, 128, 128, 6, 8, 95),
            described(4, 64, 64, 32, 7, 28),
            [2, 0, 0, 0, 256, 0, 1, 1 | 1 << 16, 28, 1, 0, 0, 0, 0],
        ]
        .into_iter()
        .enumerate()
        {
            let l = layout(&k).unwrap_or_else(|| panic!("{k:?} has no layout"));
            let (tiled, painted) = painted(&l, n as u32);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let (pieces, wrong) = read.pieces((0, l.desc.mips));
            assert!(!wrong && pieces.len() as u32 == l.desc.mips * slices(&l));
            for (p, got) in pieces.iter().zip(laid(&read, &pieces, 256)) {
                assert_eq!(got, painted[p], "{p:?} of {k:?}");
            }
        }
    }

    #[test]
    fn a_read_of_a_part_gives_the_levels_that_lie_whole_in_it() {
        let k = described(3, 1024, 1024, 3, 11, 98);
        let l = layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 9);
        // Levels 1 and 2 of slice 2 alone, as the engine asks for them when a texture gets finer.
        let (from, _) = place(&l, 2, 2);
        let (_, to) = place(&l, 1, 2);
        let read = Read { bytes: &tiled[from as usize..to as usize], offset: from, image: &l, shift: 0 };
        let (pieces, wrong) = read.pieces((1, 3));
        assert_eq!((pieces.as_slice(), wrong), (&[(1, 2), (2, 2)][..], false));
        for (p, got) in pieces.iter().zip(laid(&read, &pieces, 256)) {
            assert_eq!(got, painted[p], "{p:?}");
        }
        // A tile short: the finest is not there, and that is said.
        let short = Read { bytes: &tiled[from as usize..to as usize - 65536], ..read };
        assert_eq!(short.pieces((1, 3)), (vec![(2, 2)], true));
        assert_eq!(short.pieces((0, 1)), (vec![], true));
        // Of a volume a part is nothing.
        let v = layout(&described(4, 128, 128, 32, 8, 28)).expect("a volume's layout");
        assert_eq!(Read { bytes: &[0; 65536], offset: 0, image: &v, shift: 0 }.pieces((0, 8)), (vec![], true));
    }

    /// The engine describes a cube with fewer levels as a smaller one, and its bytes lie accordingly.
    #[test]
    fn levels_of_a_smaller_texture_are_the_larger_ones_from_their_level_on() {
        let k = described(3, 256, 256, 6, 9, 95);
        let (large, small) = (layout(&k).expect("a layout"), from_level(&k, 2).expect("a smaller one"));
        assert_eq!((small.desc.width, small.desc.mips, slices(&small)), (64, 7, 6));
        let (tiled, painted) = painted(&small, 5);
        let read = Read { bytes: &tiled, offset: 0, image: &small, shift: 2 };
        let (pieces, wrong) = read.pieces((2, 9));
        assert!(!wrong && pieces.len() == 7 * 6);
        for (&(level, slice), got) in pieces.iter().zip(laid(&read, &pieces, 256)) {
            assert_eq!(got, painted[&(level - 2, slice)]);
            assert_eq!(Rows::of(&large, level, 256), Rows::of(&small, level - 2, 256));
        }
        assert!(from_level(&k, 10).is_none());
        assert!(layout(&[1; 14]).is_none(), "a buffer");
    }

    /// `cargo test -- --ignored --nocapture what_untiling_costs`
    #[test]
    #[ignore = "a measurement"]
    fn what_untiling_costs() {
        for (what, k) in [
            ("2048x2048, blocks of 16", described(3, 2048, 2048, 1, 12, 98)),
            ("1024x1024, blocks of 16", described(3, 1024, 1024, 1, 11, 98)),
            ("1024x1024, blocks of 8", described(3, 1024, 1024, 1, 11, 71)),
            ("256x256, blocks of 16", described(3, 256, 256, 1, 9, 98)),
            ("512x512, texels of 4", described(3, 512, 512, 1, 10, 28)),
        ] {
            let l = layout(&k).expect("a layout");
            let (tiled, _) = painted(&l, 1);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let (pieces, _) = read.pieces((0, l.desc.mips));
            let mut at = 0;
            let rows: Vec<(u64, Rows)> = pieces
                .iter()
                .map(|&(level, _)| {
                    let r = Rows::of(&l, level, 256);
                    at += r.bytes().next_multiple_of(512);
                    (at - r.bytes().next_multiple_of(512), r)
                })
                .collect();
            let mut to = vec![0u8; at as usize];
            let times = (256 << 20) / tiled.len();
            let began = std::time::Instant::now();
            (0..times).for_each(|_| drop(read.lay(&pieces, &rows, &mut to)));
            let took = began.elapsed().as_secs_f64();
            println!("{what}: {:.2} ms each, {:.1} GB/s", took * 1e3 / times as f64, (times * tiled.len()) as f64 / took / 1e9);
        }
    }
}
