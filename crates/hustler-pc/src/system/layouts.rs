//! How the game's textures lie in memory (docs/PC_SYSTEM.md, "Layouts of textures").
//!
//! The textures in the game's files, and those its processor writes or reads, lie in the order they were made in: in small tiles of tiles. The
//! engine asks a library for that order: which one a texture should have, how large it is then, where each of its levels begins. That is
//! arithmetic about its data, which [`larp_formats::texture`] does; here it is answered in the form the engine reads.
use std::sync::atomic::{AtomicU32, Ordering::*};

use larp_formats::texture::{Dimension, Layout, Swizzle, Texture, TextureDesc};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, S_OK};
use windows::core::HRESULT;

use super::imports::Ours;

pub(super) fn imports() -> Vec<Ours> {
    const LIBRARY: &str = "xg_xs.dll";
    vec![(LIBRARY, "XGCreateTextureComputer", computed as *const () as usize), (LIBRARY, "XGSuggestSwizzleMode", suggest as *const () as usize)]
}

/// A texture as the engine describes it: `D3D12_RESOURCE_DESC`, whose layout is 1 for plain rows, [`TILED`] and the number of an order, or
/// 0 for whichever fits.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Described {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array: u16,
    levels: u16,
    format: u32,
    samples: u32,
    quality: u32,
    layout: u32,
    flags: u32,
}
const _: () = assert!(size_of::<Described>() == 0x38);

const TILED: u32 = 0x100;
const ROWS: u32 = 1;
const LINE: u32 = 2;
const FLAT: u32 = 3;
const SOLID: u32 = 4;
const TARGET: u32 = 1;
const DEPTH: u32 = 2;

fn fitting(of: &Described) -> Swizzle {
    if of.dimension == LINE {
        Swizzle::LINEAR
    } else if of.flags & DEPTH != 0 {
        Swizzle::SW_64KB_Z_X
    } else if of.flags & TARGET != 0 {
        Swizzle::SW_64KB_R_X
    } else {
        Swizzle::SW_4KB_S
    }
}

extern "system" fn suggest(of: *const Described, _how: u32, out: *mut u32) -> HRESULT {
    // SAFETY: the engine's description and its place for the answer, or nothing.
    match unsafe { (of.as_ref(), out.as_mut()) } {
        (Some(of), Some(out)) => {
            *out = TILED | fitting(of).0;
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

/// The levels the engine's structure has room for.
const LEVELS: usize = 15;

fn texture(of: &Described) -> Option<Texture> {
    let texture = Texture::new(&TextureDesc {
        dimension: match of.dimension {
            LINE => Dimension::Tex1d,
            FLAT => Dimension::Tex2d,
            SOLID => Dimension::Tex3d,
            _ => return None,
        },
        width: u32::try_from(of.width).ok()?,
        height: of.height,
        depth_or_array: of.depth_or_array.into(),
        mips: of.levels.into(),
        format: of.format,
        samples: of.samples.max(1),
        swizzle: match of.layout {
            0 => fitting(of),
            ROWS => Swizzle::LINEAR,
            layout if layout & !0xFF == TILED => Swizzle(layout & 0xFF),
            _ => return None,
        },
    });
    texture.ok().filter(|t| t.planes[0].layout.mips.len() <= LEVELS)
}

/// The object the engine asks: its methods, then ours.
#[repr(C)]
struct Computed {
    methods: *const Methods,
    references: AtomicU32,
    of: Described,
    levels: u32,
    texture: Texture,
}

#[repr(C)]
struct Methods([*const (); 13]);
// SAFETY: addresses of functions.
unsafe impl Sync for Methods {}

static METHODS: Methods = Methods([
    keep as *const (),       // 0x00
    let_go as *const (),     // 0x08
    levels as *const (),     // 0x10
    never::<0x18> as *const (), // its size
    never::<0x20> as *const (), // its alignment
    never::<0x28> as *const (), // where a level begins
    texel as *const (),      // 0x30
    never::<0x38> as *const (), // which texel lies somewhere
    laid_out as *const (),   // 0x40
    taken_out as *const (),  // 0x48
    in_pages as *const (),   // 0x50
    never::<0x58> as *const (),
    never::<0x60> as *const (),
]);

extern "system" fn computed(of: *const Described, out: *mut *mut Computed) -> HRESULT {
    // SAFETY: the engine's description, or nothing.
    let (Some(&of), false) = (unsafe { of.as_ref() }, out.is_null()) else { return E_INVALIDARG };
    let Some(texture) = texture(&of) else {
        tracing::warn!(?of, "a texture whose order in memory nobody knows");
        return E_INVALIDARG;
    };
    let levels = texture.planes[0].layout.mips.len() as u32;
    let computed = Computed { methods: &METHODS, references: AtomicU32::new(1), of, levels, texture };
    // SAFETY: the engine's place for a pointer.
    unsafe { out.write(Box::into_raw(Box::new(computed))) };
    S_OK
}

extern "system" fn keep(this: &Computed) -> u32 {
    this.references.fetch_add(1, Relaxed) + 1
}

extern "system" fn let_go(this: *mut Computed) -> u32 {
    // SAFETY: one of `computed`'s; the last to let go of it frees it.
    unsafe {
        let left = (*this).references.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this));
        }
        left
    }
}

/// `METHOD`: where it stands in the table.
extern "system" fn never<const METHOD: usize>(this: &Computed) -> HRESULT {
    tracing::warn!(of = ?this.of, method = format_args!("{METHOD:#x}"), "something the engine was never seen to ask of a texture's order in memory");
    E_NOTIMPL
}

// ---- Sizes and places --------------------------------------------------------------------------------------------------------------------

/// A level, as the engine reads it.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct Level {
    size: u64,
    offset: u64,
    slice: u64,
    pitch_texels: u32,
    pitch_bytes: u32,
    alignment: u32,
    /// Width and height in blocks, depth or slices: with what fills it up to whole tiles, then without; then in texels.
    padded: [u32; 3],
    blocks: [u32; 2],
    texels: [u32; 2],
    depth_or_array: u32,
    samples: u32,
    order: u32,
    turned: [u64; 2],
    tile_depth: u32,
    /// It lies with other small ones in one tile, and where: across in bits 0 to 10, down in 11 to 21.
    in_tail: u32,
    in_tail_at: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Plane {
    /// Colours or anything else, depth, stencil: 1, 7, 8.
    use_: u32,
    size: u64,
    slice: u64,
    offset: u64,
    alignment: u64,
    block_bytes: u32,
    whole_levels: u32,
    tail_levels: u32,
    levels: [Level; LEVELS],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Whole {
    size: u64,
    alignment: u64,
    levels: u32,
    planes: u32,
    plane: [Plane; 4],
    dimension: u32,
}
const _: () = assert!(size_of::<Level>() == 0x70 && size_of::<Plane>() == 0x6C8 && size_of::<Whole>() == 0x1B40);

/// The order small levels in the tail are said to have: the one of the same kind for 256 bytes.
fn tail_order(of: Swizzle) -> u32 {
    match of.0 {
        2 | 6 | 10 | 18 | 22 | 26 => Swizzle::SW_256B_D.0,
        23 | 27 => 3,
        24 => of.0,
        _ => Swizzle::SW_256B_S.0,
    }
}

fn level(of: &Described, l: &Layout, i: usize) -> Level {
    let m = &l.mips[i];
    let solid = of.dimension == SOLID;
    let array = u32::from(of.depth_or_array).max(1);
    let mut out = Level {
        pitch_texels: m.pitch * l.desc.block,
        pitch_bytes: m.pitch * l.desc.element_bytes,
        padded: [m.pitch, m.rows, if solid { m.depth_pitch } else { array }],
        blocks: [m.width, m.height],
        texels: [((of.width >> i) as u32).max(1), (of.height >> i).max(1)],
        depth_or_array: if solid { m.depth } else { array },
        samples: l.desc.samples,
        tile_depth: l.block[2],
        ..Level::default()
    };
    let slice = u64::from(m.pitch) * u64::from(m.rows) * u64::from(l.desc.element_bytes);
    match m.tail {
        None => {
            out.offset = m.offset;
            out.slice = slice * u64::from(l.desc.samples);
            out.alignment = l.alignment as u32;
            out.order = l.desc.swizzle.0;
        }
        Some(t) => {
            out.in_tail = 1;
            out.alignment = 256;
            out.order = tail_order(l.desc.swizzle);
            if l.thick {
                // (In a solid tail a level has a place, not an offset.)
                out.slice = l.alignment / u64::from(l.block[2]);
                out.in_tail_at = t.x | t.y << 11;
            } else {
                out.offset = u64::from(t.offset);
                out.slice = slice;
            }
        }
    }
    out.size = out.slice * u64::from(if solid { m.depth_pitch } else { 1 });
    out
}

extern "system" fn levels(this: &Computed, out: *mut Whole) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the engine's room for it, of plain numbers.
    let out = unsafe {
        out.write_bytes(0, 1);
        &mut *out
    };
    let planes = &this.texture.planes;
    (out.size, out.alignment) = (this.texture.size, this.texture.alignment);
    (out.levels, out.planes, out.dimension) = (this.levels, planes.len() as u32, this.of.dimension);
    // (Depth is called that only beside a stencil, or without smaller levels.)
    let depth = this.of.flags & DEPTH != 0 && (planes.len() > 1 || this.levels == 1);
    for (out, plane) in out.plane.iter_mut().zip(planes) {
        let l = &plane.layout;
        out.use_ = if plane.stencil { 8 } else { [1, 7][usize::from(depth)] };
        (out.size, out.slice, out.offset, out.alignment) = (l.size, l.slice_size, plane.offset, l.alignment);
        (out.block_bytes, out.whole_levels, out.tail_levels) = (l.desc.element_bytes, l.first_tail_mip, this.levels - l.first_tail_mip);
        for (i, out) in out.levels.iter_mut().take(l.mips.len()).enumerate() {
            *out = level(&this.of, l, i);
        }
    }
    S_OK
}

/// The bytes from the texture's beginning to one of its texels (or blocks); 0 if it has none there. (An error in that place was taken for one.)
extern "system" fn texel(this: &Computed, plane: u32, level: u32, x: u64, y: u32, z: u32, _sample: u32, bit: *mut u32) -> u64 {
    if !bit.is_null() {
        // SAFETY: the engine's place for which bit of the byte it is.
        unsafe { bit.write(0) };
    }
    let at = |plane: &larp_formats::texture::Plane| Some(plane.offset + plane.layout.offset(level, u32::try_from(x).ok()?, y, z).ok()?);
    this.texture.planes.get(plane as usize).and_then(at).unwrap_or_else(|| {
        tracing::warn!(level, x, y, z, "the engine asks for a texel outside its texture");
        0
    })
}

// ---- Bytes -------------------------------------------------------------------------------------------------------------------------------

/// A level of a slice, and how many bytes it takes in rows of `row` bytes and slices of `slice`.
struct Part<'a> {
    of: &'a Layout,
    /// Where its plane begins in the texture.
    plane: usize,
    level: u32,
    slice: u32,
    bytes: usize,
}

impl Computed {
    /// `part`: its level and slice as D3D12 counts them.
    fn part(&self, plane: u32, part: u32, row: u32, slice: u32) -> Option<Part<'_>> {
        let plane = self.texture.planes.get(plane as usize)?;
        let (of, level) = (&plane.layout, part % self.levels);
        let m = of.mips.get(level as usize)?;
        let deep = of.subresource_depth(level) as usize - 1;
        let bytes = deep * slice as usize + (m.height as usize - 1) * row as usize + m.width as usize * of.desc.element_bytes as usize;
        Some(Part { of, plane: plane.offset as usize, level, slice: part / self.levels, bytes })
    }
}

/// Lays a level that lies in rows at `from` into the texture at `to`.
extern "system" fn laid_out(this: &Computed, to: *mut u8, plane: u32, part: u32, from: *const u8, row: u32, slice: u32) -> HRESULT {
    let (Some(p), false) = (this.part(plane, part, row, slice), to.is_null() || from.is_null()) else { return E_INVALIDARG };
    // SAFETY: the engine's memory holds the whole texture, and the rows.
    let (to, from) = unsafe { (std::slice::from_raw_parts_mut(to.add(p.plane), p.of.size as usize), std::slice::from_raw_parts(from, p.bytes)) };
    match p.of.tile(to, p.level, p.slice, from, row as usize, slice as usize) {
        Ok(()) => S_OK,
        Err(why) => {
            tracing::warn!(?why, of = ?this.of, part, "a level that is not laid into its texture");
            E_INVALIDARG
        }
    }
}

/// The other way: a level of the texture at `from` into rows at `to`. (The card works out where the water of a river goes, and so the processor hears of
/// it.) `sample`: which one of a texture that has several of each texel, and those the engine does not ask for.
extern "system" fn taken_out(this: &Computed, to: *mut u8, plane: u32, part: u32, sample: u32, from: *const u8, row: u32, slice: u32) -> HRESULT {
    let (Some(p), false) = (this.part(plane, part, row, slice), sample != 0 || to.is_null() || from.is_null()) else { return E_INVALIDARG };
    // SAFETY: the engine's memory holds the whole texture, and has room for the rows.
    let (to, from) = unsafe { (std::slice::from_raw_parts_mut(to, p.bytes), std::slice::from_raw_parts(from.add(p.plane), p.of.size as usize)) };
    match p.of.detile(from, p.level, p.slice, to, row as usize, slice as usize) {
        Ok(()) => S_OK,
        Err(why) => {
            tracing::warn!(?why, of = ?this.of, part, "a level that is not taken out of its texture");
            E_INVALIDARG
        }
    }
}

// ---- Pages -------------------------------------------------------------------------------------------------------------------------------

/// The levels that fill whole pages, those that share some, how many those are, and the first of them.
#[repr(C)]
#[derive(Debug, Default, PartialEq)]
struct Shared {
    whole: u8,
    small: u8,
    pages: u32,
    first: u32,
}

/// The pages of a level of a slice.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Pages {
    width: u32,
    height: u16,
    depth: u16,
    first: u32,
}

const PAGE: u64 = 64 << 10;

/// The texture's pages of 64 KiB: how many, which levels share some, how many texels a page holds, and which are each level's (`count`: the room
/// at `out`, then how many there are, from `first` on). Of a texture with levels that share a page only the first slice's are said.
extern "system" fn in_pages(
    this: &Computed,
    all: *mut u32,
    shared: *mut Shared,
    shape: *mut [u32; 3],
    count: *mut u32,
    first: u32,
    out: *mut Pages,
) -> HRESULT {
    let l = &this.texture.planes[0].layout;
    if l.alignment != PAGE {
        return E_FAIL;
    }
    if l.thick {
        return E_NOTIMPL;
    }
    let whole = l.first_tail_mip;
    let sharing = whole < this.levels;
    let pages = match whole {
        0 => l.slice_size / PAGE,
        _ if sharing => l.mips[whole as usize - 1].offset / PAGE,
        _ => 0,
    };
    // SAFETY: each is the engine's place for it, or nothing; `out` has room for as many as `count` says.
    unsafe {
        if let Some(all) = all.as_mut() {
            *all = (l.size / PAGE) as u32;
        }
        if let Some(shared) = shared.as_mut() {
            *shared = Shared { whole: whole as u8, small: (this.levels - whole) as u8, pages: pages as u32, first: 0 };
        }
        if let Some(shape) = shape.as_mut() {
            *shape = [l.block[0] * l.desc.block, l.block[1] * l.desc.block, l.block[2]];
        }
        if let Some(count) = count.as_mut() {
            let slices = if sharing { l.slices.min(2) } else { l.slices };
            let said = (whole * slices).saturating_sub(first).min(*count);
            for i in 0..said {
                let (slice, level) = ((first + i) / whole, (first + i) % whole);
                let m = &l.mips[level as usize];
                let pages = if sharing && slice > 0 {
                    Pages::default()
                } else {
                    let first = (u64::from(slice) * l.slice_size + m.offset) / PAGE;
                    Pages { width: m.pitch / l.block[0], height: (m.rows / l.block[1]) as u16, depth: 1, first: first as u32 }
                };
                out.add(i as usize).write(pages);
            }
            *count = said;
        }
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLOURS: u32 = 28;
    const BLOCKS_16: u32 = 98;

    fn flat(width: u64, height: u32, levels: u16, format: u32, layout: u32) -> Described {
        Described {
            dimension: FLAT,
            alignment: 0,
            width,
            height,
            depth_or_array: 1,
            levels,
            format,
            samples: 1,
            quality: 0,
            layout,
            flags: 0,
        }
    }

    /// Asks as the engine does, through the methods of the object.
    fn asked<R>(of: &Described, f: impl FnOnce(&Computed) -> R) -> R {
        let mut at = std::ptr::null_mut();
        assert_eq!(computed(of, &mut at), S_OK);
        // SAFETY: just made.
        let answer = f(unsafe { &*at });
        assert_eq!(let_go(at), 0);
        answer
    }

    fn whole(of: &Described) -> Box<Whole> {
        // SAFETY: plain numbers.
        let mut out: Box<Whole> = unsafe { Box::new(std::mem::zeroed()) };
        asked(of, |c| assert_eq!(levels(c, &mut *out), S_OK));
        out
    }

    #[test]
    fn the_order_follows_from_what_a_texture_is_for() {
        let said = |of: &Described| {
            let mut out = 0;
            assert_eq!(suggest(of, 0, &mut out), S_OK);
            out
        };
        let plain = flat(256, 256, 1, COLOURS, 0);
        assert_eq!(said(&plain), 0x105);
        assert_eq!(said(&Described { flags: TARGET, ..plain }), 0x11B);
        assert_eq!(said(&Described { flags: DEPTH | 8, ..plain }), 0x118);
        assert_eq!(said(&Described { dimension: LINE, ..plain }), 0x100);
        assert_eq!(suggest(std::ptr::null(), 0, &mut 0), E_INVALIDARG);
    }

    #[test]
    fn levels_are_said_with_their_places_and_sizes() {
        // Blocks of sixteen bytes in tiles of 4 KiB: sixteen by sixteen of them, 64 by 64 texels.
        let out = whole(&flat(256, 128, 9, BLOCKS_16, 0x105));
        assert_eq!((out.levels, out.planes, out.dimension, out.alignment), (9, 1, FLAT, 4096));
        let plane = &out.plane[0];
        assert_eq!((plane.use_, plane.block_bytes, plane.whole_levels + plane.tail_levels), (1, 16, 9));
        let first = &plane.levels[0];
        assert_eq!((first.size, first.pitch_texels, first.pitch_bytes, first.texels, first.blocks), (32768, 256, 1024, [256, 128], [64, 32]));
        assert_eq!((first.padded, first.order, first.in_tail), ([64, 32, 1], 5, 0));
        // All of them lie in it, no two whole ones in one place.
        let mut places: Vec<_> = plane.levels[..plane.whole_levels as usize].iter().map(|l| (l.offset, l.offset + l.size)).collect();
        places.sort_unstable();
        assert!(places.windows(2).all(|w| w[0].1 <= w[1].0) && places.last().unwrap().1 <= plane.size);
        assert!(plane.levels[8].in_tail == 1 && plane.levels[9].size == 0);
        // In rows there are no tiles; what is for depth is called that.
        let rows = whole(&flat(100, 10, 1, COLOURS, ROWS));
        assert_eq!((rows.plane[0].levels[0].pitch_bytes, rows.plane[0].levels[0].offset), (512, 0));
        let depth = whole(&Described { flags: DEPTH, ..flat(512, 512, 1, 40, 0) });
        assert_eq!((depth.plane[0].use_, depth.plane[0].levels[0].order), (7, 24));
    }

    #[test]
    fn a_level_is_laid_where_its_texels_are_said_to_be() {
        let of = flat(128, 64, 8, COLOURS, 0x105);
        let (row, texels) = (128 * 4, 128 * 64);
        let from: Vec<u32> = (0..texels).map(|i| i as u32 | 0x5000_0000).collect();
        asked(&of, |c| {
            let mut to = vec![0u8; c.texture.size as usize];
            assert_eq!(laid_out(c, to.as_mut_ptr(), 0, 0, from.as_ptr().cast(), row, 0), S_OK);
            for (x, y) in [(0, 0), (1, 0), (127, 63), (64, 31), (33, 17)] {
                let at = texel(c, 0, 0, x, y, 0, 0, std::ptr::null_mut()) as usize;
                assert_eq!(u32::from_le_bytes(to[at..at + 4].try_into().unwrap()), from[y as usize * 128 + x as usize], "{x} {y}");
            }
            // Outside of it, and a level or a plane it has not.
            assert_eq!(texel(c, 0, 0, 128, 0, 0, 0, std::ptr::null_mut()), 0);
            assert_eq!(laid_out(c, to.as_mut_ptr(), 1, 0, from.as_ptr().cast(), row, 0), E_INVALIDARG);
            assert_eq!(laid_out(c, std::ptr::null_mut(), 0, 0, from.as_ptr().cast(), row, 0), E_INVALIDARG);
            assert_eq!(never::<0x18>(c), E_NOTIMPL);
        });
    }

    #[test]
    fn a_level_comes_back_out_of_its_texture() {
        // What the card says of a river: two bytes a texel, in rows of 256 bytes, and the engine wants them one behind the other.
        let river = Described { flags: 0x30_0000, ..flat(64, 64, 1, 50, TILED) };
        let given: Vec<u8> = (0..64 * 256).map(|i| (i % 251) as u8).collect();
        asked(&river, |c| {
            let mut rows = vec![0u8; 64 * 128];
            assert_eq!(taken_out(c, rows.as_mut_ptr(), 0, 0, 0, given.as_ptr(), 128, 64 * 128), S_OK);
            (0..64).for_each(|y| assert_eq!(rows[y * 128..][..128], given[y * 256..][..128], "row {y}"));
            for (plane, sample, to) in [(1, 0, rows.as_mut_ptr()), (0, 1, rows.as_mut_ptr()), (0, 0, std::ptr::null_mut())] {
                assert_eq!(taken_out(c, to, plane, 0, sample, given.as_ptr(), 128, 64 * 128), E_INVALIDARG);
            }
            // Rows that do not hold one.
            assert_eq!(taken_out(c, rows.as_mut_ptr(), 0, 0, 0, given.as_ptr(), 100, 6400), E_INVALIDARG);
        });
        // The same for one in tiles, level by level: what was laid into it.
        let tiles = flat(128, 64, 8, COLOURS, 0x105);
        asked(&tiles, |c| {
            let mut texture = vec![0u8; c.texture.size as usize];
            for level in 0..8 {
                let (width, height) = ((128usize >> level).max(1), (64usize >> level).max(1));
                let from: Vec<u32> = (0..width * height).map(|i| (level << 24 | i) as u32).collect();
                let (row, mut back) = (width as u32 * 4, vec![0u32; width * height]);
                assert_eq!(laid_out(c, texture.as_mut_ptr(), 0, level as u32, from.as_ptr().cast(), row, 0), S_OK);
                assert_eq!(taken_out(c, back.as_mut_ptr().cast(), 0, level as u32, 0, texture.as_ptr(), row, 0), S_OK);
                assert_eq!(back, from, "level {level}");
            }
        });
    }

    #[test]
    fn pages_are_counted_for_orders_with_tiles_as_large_as_they() {
        let of = flat(1024, 1024, 11, COLOURS, 0x11B);
        asked(&of, |c| {
            let (mut all, mut shared, mut shape, mut count) = (0, Shared::default(), [0; 3], 20);
            let mut pages = [Pages::default(); 20];
            assert_eq!(in_pages(c, &mut all, &mut shared, &mut shape, &mut count, 0, pages.as_mut_ptr()), S_OK);
            assert_eq!(shape, [128, 128, 1]);
            assert_eq!((shared.whole + shared.small, u64::from(all) * PAGE), (11, c.texture.size));
            assert_eq!((pages[0].width, pages[0].height, pages[0].depth), (8, 8, 1));
            assert_eq!(count, shared.whole.into());
            // Page by page, all but those of the small ones.
            let whole: u32 = pages[..count as usize].iter().map(|p| p.width * u32::from(p.height)).sum();
            assert_eq!(whole + shared.pages.max(1), all);
        });
        let small = flat(64, 64, 1, COLOURS, 0x105);
        let none = std::ptr::null_mut;
        asked(&small, |c| assert_eq!(in_pages(c, none(), std::ptr::null_mut(), std::ptr::null_mut(), none(), 0, std::ptr::null_mut()), E_FAIL));
    }

    #[test]
    fn what_is_no_texture_is_refused() {
        let mut at = std::ptr::null_mut();
        assert_eq!(computed(&flat(64, 64, 1, COLOURS, 7), &mut at), E_INVALIDARG);
        assert_eq!(computed(&Described { dimension: 1, ..flat(64, 64, 1, COLOURS, 0) }, &mut at), E_INVALIDARG);
        assert_eq!(computed(std::ptr::null(), &mut at), E_INVALIDARG);
        assert!(at.is_null());
    }
}
