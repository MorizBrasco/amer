//! Dispatches of more groups than a PC promises to run (`docs/PC_RENDER.md`, "Dispatches in parts").
//!
//! The console runs as many groups in a row as it is told. Direct3D promises 65,535 in each direction, and what a driver does with more is its own affair.
//! The engine asks for more where its light is finest: the rays of the screen's probes go in groups of 32 (128,832 of them were counted at 3440x1440 with
//! a probe for each 8 x 8 pixels), and eight groups gather their light for each 16 x 16 pixels. Of what does not run, the light stays that of former
//! frames, at the picture's lower edge first.
//!
//! So the numbers of groups of such a program are cut into parts on the card, just before it runs ([`Parts::cut`]): the first has the first 65,535, the next those
//! behind them, and what is left over is empty and costs next to nothing. A program adds a word of ours to its group's number
//! ([`super::plan::Source::FirstGroupX`]), which says where its part begins.
//!
//! (After Fidelity's `indirect.rs`, GPL-3.0-or-later: Darner's, after Vodka; the probes' rays by 808squigg.)
use windows::Win32::Graphics::Direct3D12::*;

use super::rays::own_buffer;
use crate::d3d::err;

/// The most groups in one direction.
pub(super) const MOST: u32 = 65_535;
const CODE: &[u8] = include_bytes!("../../shaders/parts.dxil");
/// Bytes of one part's numbers of groups.
pub(super) const EACH: u64 = 12;

/// What a program runs groups for.
#[derive(Clone, Copy)]
enum For {
    /// The rays of the screen's probes: a group for each 32 rays of a kind and one for the last of it. There is a probe for each 8 x 8 pixels at the most, and it
    /// has 128 rays: four groups for them, and room for as many again.
    Rays,
    /// Each 16 x 16 pixels, so many groups.
    Tiles(u32),
    /// Each 8 x 8 pixels of a picture that is 32 wider than the one that is drawn.
    Cells,
    /// So many groups, whatever the picture's size.
    Always(u32),
}

/// The programs whose numbers of groups can be more than [`MOST`], by hash. (Fidelity read who writes the numbers the card reads; the trail map and the light in rain
/// are from LarpCity's list.)
const OVER: [(u64, For); 19] = [
    (0x0ea6_fac3_8d09_6770, For::Tiles(4)), // DenoiseShadowMaskLDSPacked
    (0x0f30_3afc_7d91_c03a, For::Always(256 * 256)), // TrailMapBlitBlurCombineFade: one too many
    (0x1a90_e862_51be_0059, For::Cells),    // IndirectApplyDiffusionInScattering
    (0x1f1f_bd86_759b_3da2, For::Tiles(4)), // ProjDecalReduceClassification_Scalarized
    (0x2dc3_64df_5d32_78b8, For::Tiles(8)), // FinalGather_0_1_1_0
    (0x306e_8053_bb5c_7b83, For::Rays),     // ScreenProbes_TraceRays_RayBinning_BVH_Shared_ShaderBinning_WithFar
    (0x3499_2f2b_65a7_89a5, For::Tiles(4)), // TemporalResolve1_Alpha
    (0x3adb_6fc8_6da1_1a5b, For::Rays),     // ScreenProbes_TraceRays_RayBinning_BVH_Shared_ShaderBinning
    (0x559d_9f01_84e1_5fe3, For::Tiles(4)), // TraceShadowRays_Checkerboard
    (0x7188_3e40_620a_567a, For::Tiles(4)), // TemporalResolve2_Opaque_FrameStatistics
    (0x731a_3917_1b56_8298, For::Cells),    // IndirectApplyDiffusionInScattering_HeatHaze
    (0x940c_2635_dc13_12f4, For::Tiles(8)), // FinalGather_1_1_1_0
    (0x9a33_a94e_2820_9a2f, For::Tiles(4)), // TemporalResolve2_Water, where it works at the picture's full size (`water.rs`)
    (0x9ac4_b1d1_24bf_5473, For::Rays),     // ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning
    (0xb968_8048_2a17_f632, For::Tiles(4)), // ProjDecalReduceClassification_Vectorized
    (0xc418_3d3c_bee2_8e8e, For::Tiles(4)), // ProjDecalResolve_Vectorized
    (0xcad2_edef_5ece_a3ba, For::Tiles(4)), // Transmission
    (0xe4a9_f58e_3acf_cf7b, For::Tiles(4)), // ProjDecalResolve_Scalarized
    (0xf22a_76fc_b967_ee59, For::Rays),     // ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar
];

/// In how many parts a compute program runs at the most, with a picture as large as the output (none: one of the engine's own, the largest of which is 3840x2160).
pub(super) fn of(program: Option<u64>, output: Option<[u32; 2]>) -> u32 {
    let Some((_, what)) = program.and_then(|p| OVER.iter().find(|o| o.0 == p)) else { return 1 };
    let [width, height] = output.unwrap_or([3840, 2160]);
    let groups = match what {
        For::Rays => 8 * width.div_ceil(8) * height.div_ceil(8),
        // (The engine has its rows in pairs.)
        For::Tiles(each) => each * width.div_ceil(16) * 2 * height.div_ceil(32),
        For::Cells => (width + 32).div_ceil(8) * height.div_ceil(8),
        For::Always(groups) => *groups,
    };
    groups.div_ceil(MOST)
}

/// The program that cuts, for all recorders.
pub(super) struct Parts {
    signature: ID3D12RootSignature,
    state: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Parts {}
// SAFETY: as above.
unsafe impl Sync for Parts {}

impl Parts {
    pub(super) fn new(device: &ID3D12Device) -> Result<Parts, String> {
        // SAFETY: plain creations; a program of ours, with its root signature in it.
        unsafe {
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE).map_err(err("the root signature of the parts"))?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: CODE.as_ptr().cast(), BytecodeLength: CODE.len() },
                ..Default::default()
            };
            let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            Ok(Parts { signature, state: made.map_err(err("the program of the parts"))? })
        }
    }

    /// Records the cutting: the numbers at `from` into those of `count` parts, one behind the other, from `to` on (addresses of the card's; `to` on 16 bytes). What
    /// went before has to be waited for in front of it, and it behind it. The list has another compute pipeline and root signature from here on.
    ///
    /// # Safety
    /// The list is open; there are 12 bytes at `from` and as many a part at `to`, in buffers that live as long as the list runs.
    pub(super) unsafe fn cut(&self, list: &ID3D12GraphicsCommandList7, from: u64, to: u64, count: u32) {
        let words = [(from & 15) as u32, count];
        // SAFETY: the caller's; our own root signature, with these parameters.
        unsafe {
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.state);
            list.SetComputeRoot32BitConstants(0, 2, words.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, from & !15);
            list.SetComputeRootUnorderedAccessView(2, to);
            list.Dispatch(1, 1, 1);
        }
    }
}

/// A recorder's own place for the numbers of parts. Whoever cuts waits for all that went before, so it begins again from the front when it is full.
pub(super) struct Room {
    pub(super) buffer: ID3D12Resource,
    pub(super) va: u64,
    used: u64,
}

impl Room {
    const BYTES: u64 = 64 << 10;

    pub(super) fn new(device: &ID3D12Device) -> Result<Room, String> {
        let buffer = own_buffer(device, Self::BYTES)?;
        // SAFETY: a plain query.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        Ok(Room { buffer, va, used: 0 })
    }

    /// Where in the buffer so many parts go.
    pub(super) fn take(&mut self, count: u32) -> u64 {
        let bytes = (EACH * u64::from(count)).next_multiple_of(16);
        if self.used + bytes > Self::BYTES {
            self.used = 0;
        }
        let at = self.used;
        self.used += bytes;
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::{Gpu, committed};

    #[test]
    fn there_are_parts_for_all_groups_of_any_picture() {
        const RAYS: u64 = 0x306e_8053_bb5c_7b83;
        const GATHERS: u64 = 0x2dc3_64df_5d32_78b8;
        const RESOLVES: u64 = 0x3499_2f2b_65a7_89a5;
        assert!(OVER.windows(2).all(|w| w[0].0 < w[1].0), "each once, in order");
        assert_eq!((of(None, None), of(Some(0x1234), Some([5120, 2160]))), (1, 1));
        let each = |output| [RAYS, GATHERS, RESOLVES].map(|p| of(Some(p), output));
        // (What Fidelity cuts them into, which has no less than two: one is as the engine has it.)
        assert_eq!(each(Some([3440, 1440])), [10, 3, 2]);
        assert_eq!(each(None), [16, 4, 2]);
        assert_eq!(each(Some([5120, 2160])), [22, 6, 3]);
        assert_eq!(each(Some([1920, 1080])), [4, 1, 1]);
        // The light in rain (78,120 groups at 3440x1440), and the trail map, which is as large with every picture.
        let each = |output| [0x1a90_e862_51be_0059, 0x731a_3917_1b56_8298, 0x0f30_3afc_7d91_c03a].map(|p| of(Some(p), output));
        assert_eq!((each(Some([3440, 1440])), each(None), each(Some([1920, 1080]))), ([2; 3], [2; 3], [1, 1, 2]));
        // 128,832 were counted at 2649x1109 of 3440x1440, and 115,200 gather at 2560x1440.
        assert!(of(Some(RAYS), Some([3440, 1440])) * MOST > 2 * 128_832 && of(Some(GATHERS), Some([2560, 1440])) * MOST >= 115_200);
    }

    /// What this card does with more groups in a row than are promised.
    #[test]
    #[ignore = "asks the card; needs GROUPS_DXIL"]
    fn more_groups_than_are_promised() {
        let Some(gpu) = Gpu::get() else { return };
        let code = std::fs::read(std::env::var("GROUPS_DXIL").unwrap()).unwrap();
        // SAFETY: plain creations and a list of the test's, whose buffers outlive it.
        unsafe {
            let signature: ID3D12RootSignature = gpu.device.CreateRootSignature(0, &code).unwrap();
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let state: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&desc).unwrap();
            let arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() };
            let mut by: Option<ID3D12CommandSignature> = None;
            gpu.device.CreateCommandSignature(&D3D12_COMMAND_SIGNATURE_DESC { ByteStride: 12, NumArgumentDescs: 1, pArgumentDescs: &arg, NodeMask: 0 }, None, &mut by).unwrap();
            let by = by.unwrap();
            for groups in [57_600u32, 65_535, 65_536, 70_000, 115_200, 129_600, 259_200] {
                let from = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
                gpu.write_buffer(&from, 0, &[groups, 1, 1].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>());
                for direct in [true, false] {
                    let seen = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 16 + 4 * 300_000, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
                    gpu.run(|l| {
                        l.SetComputeRootSignature(&signature);
                        l.SetPipelineState(&state);
                        l.SetComputeRootUnorderedAccessView(0, seen.GetGPUVirtualAddress());
                        if direct { l.Dispatch(groups, 1, 1) } else { l.ExecuteIndirect(&by, 1, &from, 0, None, 0) }
                    });
                    let got: Vec<u32> = gpu.read_buffer(&seen, 0, 16 + 4 * 300_000).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
                    let right = got[4..].iter().enumerate().filter(|&(i, w)| *w == i as u32 + 1).count();
                    println!("{groups} asked, direct {direct}: {} ran, highest {}, {right} each at its place", got[0], got[1]);
                }
            }
        }
    }

    #[test]
    fn the_parts_together_are_the_whole() {
        let Some(gpu) = Gpu::get() else { return };
        let parts = Parts::new(&gpu.device).expect("the program");
        let mut room = Room::new(&gpu.device).expect("a place");
        let from = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
        let cases = [
            ([0, 1, 1], 3, vec![[0, 1, 1]; 3]),
            ([65_535, 1, 1], 2, vec![[65_535, 1, 1], [0, 1, 1]]),
            ([65_536, 1, 1], 2, vec![[65_535, 1, 1], [1, 1, 1]]),
            ([128_832, 1, 1], 4, vec![[65_535, 1, 1], [63_297, 1, 1], [0, 1, 1], [0, 1, 1]]),
            ([70_000, 2, 3], 2, vec![[65_535, 2, 3], [4_465, 2, 3]]),
            // More than there are parts for: the last one has the rest.
            ([200_000, 1, 1], 2, vec![[65_535, 1, 1], [134_465, 1, 1]]),
        ];
        for (n, (groups, count, want)) in cases.into_iter().enumerate() {
            // (Its place is on four bytes, not on sixteen.)
            let shift = 4 * (n as u64 % 4) + 16;
            gpu.write_buffer(&from, shift, &groups.iter().flat_map(|w: &u32| w.to_le_bytes()).collect::<Vec<_>>());
            let to = room.take(count);
            assert_eq!(to % 16, 0);
            // SAFETY: buffers of the test's, which outlive the list.
            gpu.run(|l| unsafe { parts.cut(l, from.GetGPUVirtualAddress() + shift, room.va + to, count) });
            let got: Vec<u32> = gpu.read_buffer(&room.buffer, to, EACH * u64::from(count)).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
            assert_eq!(got, want.concat(), "{groups:?} in {count}");
        }
        // The place is used again from its front.
        let first = (0..=Room::BYTES / 16).map(|_| room.take(1)).skip(1).find(|&at| at == 0);
        assert_eq!(first, Some(0));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
