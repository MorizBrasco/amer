//! The water's reflections with GI Ultra.
//!
//! What was traced for them is put together with the frames before by one program, CS_TemporalResolve2_Water, for the tiles of the picture that had rays.
//! How many groups that takes the card counts itself, into two records of one buffer: one for reflections traced at half of the picture's width and height,
//! and 64 bytes before it one for all of it. The game names the first one always. With GI Ultra the reflections are as large as the picture, so the first
//! says nothing, and water would keep the reflections it had. The program is ready for either (four groups for a tile of 16 x 16 when they are as large);
//! only the record is the wrong one.
//!
//! So when what it reads is as large as what it writes, the arguments are those before. Found by Nerr (larp-nerr f73e22b, by way of aqu1nex and VODKA #533);
//! as Fidelity has it (`crates/larp-gpu/src/draw/water.rs`). `LARP_PC_RENDER_FIDELITY=9a33a94e28209a2f` leaves them as the game says ([`super::fidelity`]).
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_UAV_DIMENSION_TEXTURE2D};

use super::records::Says;
use super::resources::What;
use super::textures::Shape;

/// CS_TemporalResolve2_Water.
pub(super) const RESOLVE: u64 = 0x9a33_a94e_2820_9a2f;
/// The title's root parameter with the table it finds its pictures in, and the entries of the one with what was traced and of the one it writes.
pub(super) const TABLE: u8 = 1;
pub(super) const TRACED: u32 = 13;
pub(super) const WRITTEN: u32 = 16;
/// The record for the whole picture lies so many bytes before the other.
const APART: u32 = 64;

/// How large the level of the plain picture is that a view shows.
pub(super) fn size(says: &Says) -> Option<[u32; 2]> {
    let (shape, desc, unordered) = match says {
        Says::Shader { resource, desc } => (resource.what()?, desc.as_ref().map(|d| &d[..]), false),
        Says::Unordered { resource, desc } => (resource.what()?, desc.as_ref().map(|d| &d[..]), true),
        Says::Placed { unordered, resource, desc } => (What::Texture { desc: *resource, address: 0 }, Some(&desc[..]), *unordered),
        Says::Constant { .. } => return None,
    };
    let What::Texture { desc: shape, .. } = shape else { return None };
    let (dimension, level) = if unordered { (D3D12_UAV_DIMENSION_TEXTURE2D.0, 2) } else { (D3D12_SRV_DIMENSION_TEXTURE2D.0, 4) };
    let level = match desc {
        None => 0,
        Some(d) if d[1] == dimension as u32 => d[level],
        Some(_) => return None,
    };
    let shape = Shape::of(&shape);
    if shape.dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 || level >= shape.mips.max(1) || shape.width == 0 || shape.height == 0 {
        return None;
    }
    Some([(shape.width >> level).max(1) as u32, (shape.height >> level).max(1)])
}

/// Where the arguments for pictures of these sizes lie, when the title names those at `address`. `before`: so many bytes of their buffer lie before them.
pub(super) fn arguments(address: u64, before: u32, sizes: Option<[[u32; 2]; 2]>) -> u64 {
    let whole = sizes.is_some_and(|[traced, written]| traced == written) && before >= APART && address.is_multiple_of(4);
    let at = if whole { address - u64::from(APART) } else { address };
    say(sizes, whole);
    at
}

/// Says so when it changes (a setting, or the size of the picture), a few times.
fn say(sizes: Option<[[u32; 2]; 2]>, whole: bool) {
    type Last = (u32, Option<(Option<[[u32; 2]; 2]>, bool)>);
    static LAST: Mutex<Last> = Mutex::new((0, None));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.0 < 16 && last.1 != Some((sizes, whole)) {
        *last = (last.0 + 1, Some((sizes, whole)));
        match sizes {
            Some([traced, written]) => {
                let which = if whole { "its groups are those for the whole picture" } else { "its groups are those the game names" };
                tracing::info!("PC renderer: the water's reflections are traced at {traced:?} and put together at {written:?}: {which}");
            }
            None => tracing::info!("PC renderer: the water's reflections: nobody knows how large their pictures are, their groups are those the game names"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain picture the title placed in memory: so large, with so many levels, and the view of one of them.
    fn picture(unordered: bool, size: [u32; 2], levels: u32, level: u32) -> Says {
        let mut desc = [0; 16];
        (desc[0], desc[1], desc[if unordered { 2 } else { 4 }]) = (10, 4, level);
        Says::Placed { unordered, resource: [3, 0, 0, 0, size[0], 0, size[1], 1 | levels << 16, 10, 1, 0, 0, 0, 0], desc }
    }

    #[test]
    fn the_size_of_a_picture_is_that_of_the_level_a_view_shows() {
        assert_eq!(size(&picture(false, [2646, 1108], 1, 0)), Some([2646, 1108]));
        assert_eq!(size(&picture(true, [2646, 1108], 2, 1)), Some([1323, 554]));
        assert_eq!(size(&picture(false, [5, 1], 3, 2)), Some([1, 1]));
        // No such level, no such picture, no plain picture, none at all.
        assert_eq!(size(&picture(false, [2646, 1108], 1, 1)), None);
        assert_eq!(size(&picture(false, [0, 1108], 1, 0)), None);
        let Says::Placed { resource, mut desc, .. } = picture(false, [64, 64], 1, 0) else { unreachable!() };
        desc[1] = 5;
        assert_eq!(size(&Says::Placed { unordered: false, resource, desc }), None);
        assert_eq!(size(&Says::Constant { address: 0x1000, size: 256 }), None);
    }

    #[test]
    fn the_arguments_are_those_for_the_whole_picture_when_the_reflections_are_as_large() {
        let (whole, half) = ([2646, 1108], [1323, 554]);
        assert_eq!(arguments(0x1040, 64, Some([whole, whole])), 0x1000);
        assert_eq!(arguments(0x1080, 128, Some([whole, whole])), 0x1040);
        assert_eq!(arguments(0x1040, 64, Some([half, whole])), 0x1040);
        // Another buffer lies before this one, or nobody knows. What cannot be arguments stays what it is.
        assert_eq!(arguments(0x1040, 63, Some([whole, whole])), 0x1040);
        assert_eq!(arguments(0x1040, 0, Some([whole, whole])), 0x1040);
        assert_eq!(arguments(0x1042, 66, Some([whole, whole])), 0x1042);
        assert_eq!(arguments(0x1040, 64, None), 0x1040);
    }
}
