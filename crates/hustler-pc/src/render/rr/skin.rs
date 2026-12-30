//! Where the light under skin changed the picture.
//!
//! NVIDIA's model wants to know it as a brightness: that of the picture behind this light less that in front of it, `(r + 2g + b) / 4`, and nought where there
//! is no skin (DLSS-RR guide, 4.1.12). The engine gathers the light somewhere else and adds it to the picture with a run of draws, each of some tiles of
//! the screen. In front of the first one the picture's brightness is written down ([`begin`]). Where the run is over, that is taken from the picture's
//! brightness then ([`done`]): in front of a draw of another program into the picture or of one of these into another, in front of whatever the engine has
//! a barrier of the picture for, and at the segment's end. (`behind.rs` is what the recorder does there.)
//!
//! A call takes the one of its frame, or that of the frame before if its own is recorded later. Without skin in the picture there is none.
//!
//! From Fidelity (`larp-gpu`'s `rr/skin.rs`, GPL-3.0-or-later), which has it from beer 0.13.0.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::super::textures::{Tex, as_desc};
use super::copies::{Held, Ours, Places, lock};
use super::{Now, guides};

const CODE: &[u8] = include_bytes!("../../../shaders/rr_skin.dxil");
/// One half for each point.
const FORMAT: u32 = 54;
/// A change of brightness no larger than this is none.
const LEAST: f32 = 1e-6;
/// One made so many frames before the call, or more, is not given.
const FRESH: u64 = 2;
const GROUP: u32 = 8;

/// A guide, of the picture's size.
pub(crate) type Guide = Held<[u32; 2], Ours>;

struct Pass {
    signature: ID3D12RootSignature,
    state: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

static PASS: OnceLock<Pass> = OnceLock::new();
/// The size of the picture the last call was for: of others nobody wants a guide. (Nought: there was none yet.)
static ASKED: AtomicU64 = AtomicU64::new(0);

struct Shelf {
    places: Places<[u32; 2], Ours>,
    /// The finished ones, the newest last.
    done: Vec<(Now, Guide)>,
}
static SHELF: Mutex<Shelf> = Mutex::new(Shelf { places: Places::new(), done: Vec::new() });

/// The light under skin is being drawn into a picture whose brightness in front of that is written down.
pub(crate) struct Run {
    pub(crate) picture: Arc<Tex>,
    guide: Guide,
    /// The format the picture is read in.
    format: u32,
    now: Now,
}

/// Makes the pass, once.
pub(super) fn start(device: &ID3D12Device) -> Result<(), String> {
    if PASS.get().is_some() {
        return Ok(());
    }
    let what = "the guide with the light under skin";
    let range = |kind, at| D3D12_DESCRIPTOR_RANGE1 {
        RangeType: kind,
        NumDescriptors: 1,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: at,
        ..Default::default()
    };
    let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1)];
    let parameters = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: 4, ..Default::default() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let signature = guides::signature(device, &parameters, what)?;
    let state = guides::state(device, &signature, CODE, what)?;
    let _ = PASS.set(Pass { signature, state });
    Ok(())
}

/// The format light is read in from a picture of this one. (Others are no light.)
fn format(of: u32) -> Option<u32> {
    match of {
        9 | 10 => Some(10),
        1 | 2 => Some(2),
        26 => Some(26),
        _ => None,
    }
}

fn pack([width, height]: [u32; 2]) -> u64 {
    u64::from(width) << 32 | u64::from(height)
}

/// The light under skin is about to be drawn into `picture`. `None`: nobody wants a guide of that. ([`record`] has to write the brightness down.)
pub(crate) fn begin(device: &ID3D12Device, now: Now, picture: &Arc<Tex>) -> Result<Option<Run>, String> {
    let t = &picture.title;
    let size = [t.width as u32, t.height];
    let asked = ASKED.load(Relaxed);
    if PASS.get().is_none() || asked != 0 && asked != pack(size) {
        return Ok(None);
    }
    let flat = t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && t.depth <= 1 && t.mips <= 1 && t.samples == 1;
    let format = format(picture.format).filter(|_| flat).ok_or_else(|| format!("the light under skin is added to a picture we do not know ({t:?})"))?;
    let make = |size: &[u32; 2]| guides::texture(device, *size, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "guide with the light under skin").map(Ours);
    let guide = lock(&SHELF).places.one(size, make)?;
    Ok(Some(Run { picture: picture.clone(), guide, format, now }))
}

/// The pass for a run: writes the picture's brightness down, or (`after`) takes that from what it is now. The picture is at home. The views go to two places
/// in a row (`hands`) of the heap that is set, which the card has at `table`; the list's program and its arguments are ours afterwards.
pub(crate) fn record(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, run: &Run, after: bool, hands: [D3D12_CPU_DESCRIPTOR_HANDLE; 2], table: D3D12_GPU_DESCRIPTOR_HANDLE) -> bool {
    let words = [run.format, 4, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, 0, 1, 0, 0, 0, 0];
    let (Some(pass), Some((words, _))) = (PASS.get(), run.picture.view(Some(&words), false)) else { return false };
    let (guide, size) = (&run.guide.of.0, run.guide.form);
    let written = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT(FORMAT as i32), ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
    // SAFETY: textures that live, with descriptions they take; places nobody else has.
    unsafe {
        device.CreateShaderResourceView(&run.picture.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&words)), hands[0]);
        device.CreateUnorderedAccessView(guide, None, Some(&written), hands[1]);
    }
    let words = [size[0], size[1], u32::from(after), LEAST.to_bits()];
    guides::turn(list, &[guide], true);
    // SAFETY: an open list with the heap set; the pass lives as long as the program, and the guide until the card is through with the list ([`Held`]).
    unsafe {
        list.SetComputeRootSignature(&pass.signature);
        list.SetPipelineState(&pass.state);
        list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, table);
        list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
    }
    guides::turn(list, &[guide], false);
    true
}

/// The run is over and its guide finished.
pub(crate) fn done(run: Run) {
    let (now, guide) = (run.now, run.guide);
    let done = &mut lock(&SHELF).done;
    // (The last one of a frame counts.)
    done.retain(|(then, g)| then.generation == now.generation && then.frame + FRESH > now.frame && (*then != now || g.form != guide.form));
    done.push((now, guide));
}

/// Which one a call gets for a picture of `render`: of its frame, or the newest that is not too old. (None of a later frame: the card may write that after
/// the call.)
fn pick(all: impl Iterator<Item = (Now, [u32; 2])>, now: Now, render: [u32; 2]) -> Option<usize> {
    let fits = |(_, (then, size)): &(usize, (Now, [u32; 2]))| *size == render && then.generation == now.generation && then.frame <= now.frame && now.frame - then.frame < FRESH;
    all.enumerate().filter(fits).max_by_key(|(_, (then, _))| then.frame).map(|(i, _)| i)
}

/// The guide for a call for a picture of `render`.
pub(crate) fn of_call(now: Now, render: [u32; 2]) -> Option<Guide> {
    ASKED.store(pack(render), Relaxed);
    let done = &lock(&SHELF).done;
    pick(done.iter().map(|(then, guide)| (*then, guide.form)), now, render).map(|i| done[i].1.clone())
}

pub(super) fn forget() {
    ASKED.store(0, Relaxed);
    lock(&SHELF).done.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_gets_the_guide_of_its_frame_and_size() {
        let render = [2656, 1104];
        let at = |frame| Now { frame, generation: 1 };
        let all = [(at(9), render), (at(10), render), (at(10), [1328, 552]), (at(9), render)];
        let pick = |all: &[(Now, [u32; 2])], now, render| pick(all.iter().copied(), now, render);
        // Its own frame's, though one was finished later.
        assert_eq!(pick(&all, at(10), render), Some(1));
        assert_eq!(pick(&all, at(10), [1328, 552]), Some(2));
        assert_eq!(pick(&all, at(10), [640, 360]), None);
        // None of its frame: the newest one, if it is not too old.
        assert_eq!(pick(&all[..1], at(10), render), Some(0));
        assert_eq!(pick(&[all[0], all[3]], at(10), render), Some(1));
        assert_eq!(pick(&all[..1], at(9 + FRESH), render), None);
        // One of a later frame, or of textures that are others since.
        assert_eq!(pick(&all[..1], at(8), render), None);
        assert_eq!(pick(&all, Now { frame: 10, generation: 2 }, render), None);
    }

    #[test]
    fn light_is_read_as_it_was_written() {
        assert_eq!([1, 2, 9, 10, 26].map(format), [2, 2, 10, 10, 26].map(Some));
        assert_eq!([28, 29, 24, 87].map(format), [None; 4]);
    }
}
