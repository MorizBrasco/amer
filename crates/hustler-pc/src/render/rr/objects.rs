//! What moves by itself and is seen only in a reflection: the car behind the camera in a shop window.
//!
//! The model wants to know where the thing a point reflects was in the frame before. Where the thing is on the screen itself, its own motion there says
//! so. Of what is not, the engine's rays say which instance they met, and an instance's place is in the list its structure is built from:
//!
//! * The program that traces the surfaces' reflections writes three words for each ray, the second one's upper 15 bits the instance ([`traced`]).
//! * Behind each build of the structure those rays go through, its instances are copied ([`Store::take`]).
//! * Before the pass that makes the guides ([`Store::prepare`]) each instance finds itself in the frame before: the one of the same bottom level that was
//!   nearest, after the eye's own step, and no farther than four metres. One that finds none is taken as at rest.
//!
//! Only words of the call's own frame are used: the same number may be another thing's a frame later.
//!
//! From Fidelity (`larp-gpu`'s `rr/objects.rs`, GPL-3.0-or-later), which has it from beer 0.13.0.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::super::rays::own_buffer;
use super::copies::lock;
use super::{Now, guides};

const TAKE: &[u8] = include_bytes!("../../../shaders/rr_objects_take.dxil");
/// `ask`, `pair`, `reset`, `keep`.
const STEPS: [&[u8]; 4] = [
    include_bytes!("../../../shaders/rr_objects_ask.dxil"),
    include_bytes!("../../../shaders/rr_objects_pair.dxil"),
    include_bytes!("../../../shaders/rr_objects_reset.dxil"),
    include_bytes!("../../../shaders/rr_objects_keep.dxil"),
];

/// So many instances at most: a word has 15 bits for one, all of them set where the ray met nothing.
const MOST: u32 = 32767;
/// The buffers as the programs have them (`shaders/rr_objects.hlsl`): a list of instances; and the pairs with what is needed to find them.
const LIST: u64 = 16 + (MOST as u64 + 1) * 64;
const BUCKETS: u32 = 65536;
const PAIRS: u64 = 16 + (MOST as u64 + 1) * (96 + 4 + 4 + 4) + BUCKETS as u64 * 4;
/// Threads of a group.
const GROUP: u32 = 64;
/// So many frames' words are remembered.
const FRAMES: usize = 4;

/// The passes and their buffers.
pub(crate) struct Store {
    take: (ID3D12RootSignature, ID3D12PipelineState),
    signature: ID3D12RootSignature,
    steps: [ID3D12PipelineState; 4],
    /// The instances of this frame and of the one before, and the pairs of both, with their addresses.
    now: (ID3D12Resource, u64),
    before: (ID3D12Resource, u64),
    pairs: (ID3D12Resource, u64),
    /// Instances were taken at all.
    taken: AtomicBool,
    /// Whose frame's are in `before`.
    kept: Mutex<Option<Now>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Store {}
// SAFETY: as above.
unsafe impl Sync for Store {}

/// What programs wrote so far is there for those that come.
fn wait(list: &ID3D12GraphicsCommandList7) {
    let all = [D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    }];
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() } };
    // SAFETY: an open list, and a barrier that lives for the call.
    unsafe { list.Barrier(&[group]) };
}

impl Store {
    pub(super) fn new(device: &ID3D12Device) -> Result<Store, String> {
        let what = "what moves in reflections";
        let words = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: 4, ..Default::default() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let bytes = |kind, register| D3D12_ROOT_PARAMETER1 {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: register, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let (read, written) = (D3D12_ROOT_PARAMETER_TYPE_SRV, D3D12_ROOT_PARAMETER_TYPE_UAV);
        let take = guides::signature(device, &[words, bytes(read, 0), bytes(written, 0)], what)?;
        let signature = guides::signature(device, &[words, bytes(written, 0), bytes(written, 1), bytes(written, 2)], what)?;
        let [ask, pair, reset, keep] = STEPS.map(|code| guides::state(device, &signature, code, what));
        let buffer = |bytes| {
            let made = own_buffer(device, bytes)?;
            // SAFETY: a plain query.
            let va = unsafe { made.GetGPUVirtualAddress() };
            Ok::<_, String>((made, va))
        };
        Ok(Store {
            steps: [ask?, pair?, reset?, keep?],
            take: (take.clone(), guides::state(device, &take, TAKE, what)?),
            signature,
            now: buffer(LIST)?,
            before: buffer(LIST)?,
            pairs: buffer(PAIRS)?,
            taken: AtomicBool::new(false),
            kept: Mutex::new(None),
        })
    }

    /// A structure was built at `top` of `count` instances, which are at `instances` on the card. Whether anything was recorded: the list's programs and what
    /// they take are ours then.
    pub(crate) fn take(&self, list: &ID3D12GraphicsCommandList7, top: u64, instances: u64, count: u32) -> bool {
        if top == 0 || instances == 0 || count == 0 || !TRACED.iter().any(|t| t.load(Relaxed) == top) {
            return false;
        }
        let count = count.min(MOST);
        wait(list);
        // SAFETY: an open list; objects of ours that live as long as the program; instances the caller keeps until the card is through with the list.
        unsafe {
            list.SetComputeRootSignature(&self.take.0);
            list.SetPipelineState(&self.take.1);
            list.SetComputeRoot32BitConstants(0, 4, [0, 0, 0, count].as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, instances);
            list.SetComputeRootUnorderedAccessView(2, self.now.1);
            list.Dispatch(count.div_ceil(GROUP), 1, 1);
        }
        wait(list);
        if !self.taken.swap(true, Relaxed) {
            tracing::info!("Ray Reconstruction: what moves in reflections is followed ({count} instances)");
        }
        true
    }

    /// Puts each instance beside itself in the frame before, for a call in frame `now` whose last frame's eye is `step` from its own; and keeps this
    /// frame's for the next. `wanted`: somebody reads the pairs. Whether they are there; the list's programs and what they take are ours in any case.
    pub(crate) fn prepare(&self, list: &ID3D12GraphicsCommandList7, now: Now, step: [f32; 3], wanted: bool) -> bool {
        if !self.taken.load(Relaxed) {
            return false;
        }
        let history = {
            let last = lock(&self.kept).replace(now);
            last == Some(Now { frame: now.frame.wrapping_sub(1), ..now })
        };
        let pairs = history && wanted;
        let words = [step[0].to_bits(), step[1].to_bits(), step[2].to_bits(), u32::from(history)];
        let (each, buckets) = ((MOST + 1).div_ceil(GROUP), (BUCKETS / 4).div_ceil(GROUP));
        let steps = [(0, each), (1, each), (2, buckets), (3, each)];
        // SAFETY: an open list; objects of ours that live as long as the program.
        unsafe {
            list.SetComputeRootSignature(&self.signature);
            list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
            for (i, buffer) in [&self.now, &self.before, &self.pairs].into_iter().enumerate() {
                list.SetComputeRootUnorderedAccessView(1 + i as u32, buffer.1);
            }
            // (`ask` and `pair` find them; `reset` and `keep` are for the next frame.)
            for &(step, groups) in if pairs { &steps[..] } else { &steps[2..] } {
                wait(list);
                list.SetPipelineState(&self.steps[step]);
                list.Dispatch(groups, 1, 1);
            }
        }
        wait(list);
        pairs
    }

    /// The pairs, and so many words of them.
    pub(super) fn pairs(&self) -> (&ID3D12Resource, u32) {
        (&self.pairs.0, (PAIRS / 4) as u32)
    }
}

/// The structures the reflections' rays went through last, the newest first: two, for a frame's may be built in two places in turn, and a frame's build
/// comes before its rays.
static TRACED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// What the rays of a frame met: three words for each.
#[derive(Clone)]
pub(crate) struct Words {
    buffer: ID3D12Resource,
    /// The first one's place in the buffer, in words, and how many.
    first: u64,
    count: u64,
    now: Now,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Words {}

/// The newest last.
static WORDS: Mutex<Vec<Words>> = Mutex::new(Vec::new());

/// The surfaces' reflections were traced through the structure at `top`; what the rays met is in `buffer` from byte `at` on, `bytes` of it.
pub(crate) fn traced(now: Now, top: u64, buffer: &ID3D12Resource, at: u64, bytes: u64) {
    let newest = TRACED[0].swap(top, Relaxed);
    if newest != top {
        TRACED[1].store(newest, Relaxed);
    }
    if at % 4 != 0 || bytes < 12 {
        return;
    }
    let mut all = lock(&WORDS);
    all.retain(|w| w.now != now);
    if all.len() >= FRAMES {
        all.remove(0);
    }
    all.push(Words { buffer: buffer.clone(), first: at / 4, count: bytes / 4, now });
}

/// So many texels are in a row of the words for a picture of `render` whose reflections are so much smaller (`shift`): there are three words for each
/// texel, and halves are rounded up or down.
fn row(words: u64, render: [u32; 2], shift: u32) -> Option<u32> {
    let sizes = [render.map(|n| n.div_ceil(1 << shift)), render.map(|n| n >> shift)];
    sizes.into_iter().find(|s| !s.contains(&0) && u64::from(s[0]) * u64::from(s[1]) * 3 == words).map(|s| s[0])
}

/// The words of a call's own frame, and how many texels are in a row of them.
pub(crate) fn words(now: Now, render: [u32; 2], shift: u32) -> Result<(Words, u32), String> {
    let all = lock(&WORDS);
    let words = all.iter().rev().find(|w| w.now == now).ok_or("the reflections of this frame are not traced yet")?;
    let row = row(words.count, render, shift).ok_or_else(|| format!("{} words for a picture of {render:?}, whose reflections are {shift} times halved", words.count))?;
    Ok((words.clone(), row))
}

impl Words {
    /// The buffer, the first word and how many, as a view wants them.
    pub(crate) fn view(&self) -> (&ID3D12Resource, u64, u32) {
        (&self.buffer, self.first, self.count as u32)
    }
}

/// How far the last frame's eye is from this one's, by the last frame's camera as seen from this frame's eye: each of its axes, with how far the origin is
/// along it.
pub(super) fn eye_step(rows: &[[f32; 4]; 3]) -> [f32; 3] {
    std::array::from_fn(|i| -rows.iter().map(|r| r[3] * r[i]).sum::<f32>())
}

pub(super) fn forget() {
    lock(&WORDS).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_three_words_for_each_texel_of_the_reflections() {
        assert_eq!(row(3 * 1920 * 1080, [1920, 1080], 0), Some(1920));
        assert_eq!(row(3 * 960 * 540, [1920, 1080], 1), Some(960));
        // Halves, rounded either way.
        assert_eq!([row(3 * 1720 * 720, [3439, 1439], 1), row(3 * 1719 * 719, [3439, 1439], 1)], [Some(1720), Some(1719)]);
        assert_eq!([row(3 * 960 * 540, [1920, 1080], 0), row(3 * 1920 * 1080 + 1, [1920, 1080], 0), row(0, [0, 0], 0)], [None; 3]);
    }

    #[test]
    fn the_last_eye_is_where_its_own_axes_say() {
        // It looked along the world's axes, two to the right of where this one is, one below and five behind.
        let rows = [[1.0, 0.0, 0.0, -2.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, -5.0]];
        assert_eq!(eye_step(&rows), [2.0, -1.0, 5.0]);
        // Turned by a quarter: its right is the world's back.
        let rows = [[0.0, 0.0, 1.0, -2.0], [0.0, 1.0, 0.0, 0.0], [-1.0, 0.0, 0.0, 0.0]];
        assert_eq!(eye_step(&rows), [0.0, 0.0, 2.0]);
    }
}
