//! Whether a D3D12 device narrows an f32 to an f16 as the console does.
//!
//! DXIL leaves the rounding of `fptrunc` and of `legacyF32ToF16` (HLSL's `f32tof16`) to the
//! device, so the lowering has the bits worked out in integers. A device that gives the
//! console's bits for every value of [`cases`] may convert itself (bit 32 of `LARP_HOST_FLOAT`):
//! `fptrunc` to nearest even ([`check_nearest`]), `legacyF32ToF16` toward zero
//! ([`check_toward_zero`]), each on its own answer. Both run what the lowering emits
//! (`lower::host_half_nearest_of`, `lower::host_half_toward_zero_of`).
//!
//! Adapted from upstream's `emit/fp16_probe.rs` (GPL-3.0), its two conversions only.

/// The half at or below the finite magnitude `a` (an f32's bits, under 65536), what of `a`'s
/// mantissa was cut off for it, and the size of the half's last place in the same units.
fn cut(a: u32) -> (u16, u32, u32) {
    let e = a >> 23;
    // Under 2^-25, half the smallest denormal: no part of it counts.
    if e < 102 {
        return (0, 0, 2);
    }
    // Denormal halves are whole numbers of 2^-24, as those of the first normal binade are.
    let shift = 126 - e.min(113);
    let m = a & 0x7F_FFFF | 0x80_0000;
    let half = ((e.max(113) - 113) << 10) + (m >> shift);
    (half as u16, m & ((1 << shift) - 1), 1 << shift)
}

/// The sign and quieted payload a NaN `x` keeps, or infinity's half for an infinite `x`.
fn not_finite(x: u32) -> Option<u16> {
    let (sign, a) = ((x >> 16) as u16 & 0x8000, x & 0x7FFF_FFFF);
    match a {
        0x7F80_0001.. => Some(sign | 0x7E00 | (a >> 13) as u16 & 0x3FF),
        0x7F80_0000 => Some(sign | 0x7C00),
        _ => None,
    }
}

/// The f32 with the bits `x` as an f16, to the nearest, a tie to the even one: the console's.
pub(super) fn nearest_even(x: u32) -> u16 {
    if let Some(h) = not_finite(x) {
        return h;
    }
    let (sign, a) = ((x >> 16) as u16 & 0x8000, x & 0x7FFF_FFFF);
    // 65520, half a last place past the largest half, is a tie to infinity.
    if a >= 0x477F_F000 {
        return sign | 0x7C00;
    }
    let (half, rest, place) = cut(a);
    let up = rest > place / 2 || rest == place / 2 && half & 1 == 1;
    // (a carry out of the mantissa is the next exponent)
    sign | (half + u16::from(up))
}

/// The f32 with the bits `x` as an f16, toward zero: the console's. A finite value past the
/// largest half gives that half.
pub(super) fn toward_zero(x: u32) -> u16 {
    if let Some(h) = not_finite(x) {
        return h;
    }
    let (sign, a) = ((x >> 16) as u16 & 0x8000, x & 0x7FFF_FFFF);
    sign | if a >= 0x477F_E000 { 0x7BFF } else { cut(a).0 }
}

/// The values a device converts: around halves at every kind of edge, the half itself and the
/// tie above it, each with its neighbours; the ends of f32; infinities and NaNs. All with both
/// signs.
#[cfg(any(test, feature = "host"))]
fn cases() -> Vec<u32> {
    #[rustfmt::skip]
    const HALVES: [u16; 18] = [
        0, 1, 2, 3, 0x1FF, 0x200, 0x3FE, 0x3FF, // denormals
        0x400, 0x401, 0x7FF, 0x800, // the first normal binade
        0x3555, 0x3BFF, 0x3C00, 0x3C01, // under and over 1
        0x7BFE, 0x7BFF, // the largest
    ];
    #[rustfmt::skip]
    const OTHERS: [u32; 15] = [
        0x0000_0001, 0x007F_FFFF, 0x0080_0000, // f32 denormals and the smallest normal
        0x477F_FFFF, 0x4780_0000, 0x5015_02F9, 0x7F7F_FFFF, // past the halves
        0x7F80_0000, // infinity
        0x7F80_0001, 0x7F80_2000, 0x7FBF_E000, 0x7FBF_FFFF, // signalling NaNs
        0x7FC0_0000, 0x7FC0_1234, 0x7FFF_FFFF, // quiet NaNs
    ];
    let edges = HALVES.iter().flat_map(|&h| {
        let units = |v: f32| (v / 16_777_216.0).to_bits();
        let (at, tie) = match h {
            0..0x400 => (units(f32::from(h)), units(f32::from(h) + 0.5)),
            _ => (
                0x3800_0000 + (u32::from(h) << 13),
                0x3800_1000 + (u32::from(h) << 13),
            ),
        };
        [at, tie]
            .into_iter()
            .flat_map(|x| [x.wrapping_sub(1), x, x + 1])
    });
    edges
        .chain(OTHERS)
        .flat_map(|x| [x, x ^ 0x8000_0000])
        .collect()
}

/// The first of `inputs` whose dword in `got` is not `want`'s half with nothing above it. Any
/// NaN will do for a NaN, whatever its sign and payload.
#[cfg(any(test, feature = "host"))]
fn wrong(inputs: &[u32], got: &[u32], want: fn(u32) -> u16) -> Option<String> {
    let nan = |h: u32| (0x7C01..=0x7FFF).contains(&(h & !0x8000));
    inputs.iter().zip(got).find_map(|(&x, &got)| {
        let want = u32::from(want(x));
        let right = got == want || nan(got) && nan(want);
        (!right).then(|| format!("{x:#010x} gave {got:#010x}, not {want:#06x}"))
    })
}

/// The root slot of the values (SRV) and of the halves (UAV).
#[cfg(any(test, feature = "host"))]
const SLOT: u8 = 0;
/// Threads in a group: one value each.
#[cfg(any(test, feature = "host"))]
const GROUP: u32 = 64;

/// The compute shader: thread `i` converts dword `i`, to nearest even (`nearest`) or toward
/// zero, as the lowering does. The values come from memory, so that the GPU converts them and
/// not the driver's compiler.
#[cfg(any(test, feature = "host"))]
fn shader(nearest: bool) -> Vec<u8> {
    use super::bitcode::{Attr, Bin, Cast, Term};
    let mut s = super::shader::Shader::new(false);
    s.threads = Some([GROUP, 1, 1]);
    let e = s.entry;
    let (input, output) = (s.root_srv_handle(SLOT), s.root_uav_handle(SLOT));
    let (i32t, f32t, void) = (s.t.i32, s.t.f32, s.t.void);
    let (zero, two, align) = (s.m.i32(0), s.m.i32(2), s.m.i32(4));
    let (one_dword, undef) = (s.m.i8(1), s.m.undef(i32t));
    let i = s.op(e, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
    let at = s.m.bin(e, Bin::Shl, i, two);
    let ret = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
    let load = [input, at, undef, one_dword, align];
    let word = s.op(e, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &load);
    let bits = s.m.extract(e, word, 0);
    let f = s.m.cast(e, Cast::Bitcast, bits, f32t);
    let half = if nearest {
        super::lower::host_half_nearest_of(&mut s, e, f)
    } else {
        super::lower::host_half_toward_zero_of(&mut s, e, f, bits)
    };
    let store = [
        output, at, undef, half, undef, undef, undef, one_dword, align,
    ];
    s.op(e, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &store);
    s.m.terminate(e, Term::Ret);
    s.finish()
}

#[cfg(any(feature = "host", all(test, windows)))]
pub use device::{check_nearest, check_toward_zero};

#[cfg(any(feature = "host", all(test, windows)))]
mod device {
    use std::time::{Duration, Instant};

    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
    use windows::core::{Error, Interface};

    use super::super::shader::ROOT_CBV_SPACE;
    use super::{GROUP, SLOT, cases, nearest_even, shader, toward_zero, wrong};

    /// How long the device may take. The work is a few microseconds; a device kept busy this long
    /// by another process counts as one that gives a wrong answer. The answer is part of every
    /// shader's identity, so a wait is far cheaper than a wrong "no" (a lost device says so at
    /// once).
    const PATIENCE: Duration = Duration::from_secs(10);

    /// Whether `fptrunc` on `device`, which must report native 16-bit operations, rounds to
    /// nearest even as the console does. `Err` says what it got wrong, or why it could not be
    /// asked. The work goes to `queue`, which nothing else may be using.
    pub fn check_nearest(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> Result<(), String> {
        check(device, queue, &shader(true), nearest_even)
    }

    /// Whether `legacyF32ToF16` on `device`, with the fix the lowering adds, narrows toward zero
    /// as the console does; as [`check_nearest`], but no 16-bit operations are needed.
    pub fn check_toward_zero(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
    ) -> Result<(), String> {
        check(device, queue, &shader(false), toward_zero)
    }

    fn check(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        code: &[u8],
        want: fn(u32) -> u16,
    ) -> Result<(), String> {
        let inputs = cases();
        let got = run(device, queue, code, &inputs)?;
        wrong(&inputs, &got, want).map_or(Ok(()), Err)
    }

    fn buffer(
        device: &ID3D12Device,
        bytes: usize,
        heap: D3D12_HEAP_TYPE,
        state: D3D12_RESOURCE_STATES,
    ) -> windows::core::Result<ID3D12Resource> {
        let flags = if heap == D3D12_HEAP_TYPE_DEFAULT {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: heap,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut made = None;
        // SAFETY: the descriptions and the out pointer are live locals.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut made,
            )?;
        }
        made.ok_or_else(Error::empty)
    }

    /// The root signature of [`shader`]: a raw root SRV and a raw root UAV.
    fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
        let params = [D3D12_ROOT_PARAMETER_TYPE_SRV, D3D12_ROOT_PARAMETER_TYPE_UAV].map(|kind| {
            D3D12_ROOT_PARAMETER {
                ParameterType: kind,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: u32::from(SLOT),
                        RegisterSpace: ROOT_CBV_SPACE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            }
        });
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            ..Default::default()
        };
        let mut blob: Option<ID3DBlob> = None;
        // SAFETY: `desc` points at the live `params`; the blob's bytes are read while it lives.
        unsafe {
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(Error::empty)?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            device.CreateRootSignature(0, bytes)
        }
    }

    /// Runs `code` ([`shader`]) on `queue` over `inputs` and waits: the dword each gave.
    pub(super) fn run(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        code: &[u8],
        inputs: &[u32],
    ) -> Result<Vec<u32>, String> {
        let err = |e: Error| e.to_string();
        let root = root_signature(device).map_err(|e| format!("no root signature: {e}"))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer, which the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        };
        // SAFETY: `desc` points at the live `root` and `code`.
        let pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&desc) }
            .map_err(|e| format!("no pipeline: {e}"))?;
        // Every thread of the last group reads and writes, and a root view has no bounds: both
        // buffers hold whole groups (the values past `inputs` are zeros).
        let groups = inputs.len().div_ceil(GROUP as usize);
        let bytes = 4 * groups * GROUP as usize;
        let upload = buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )
        .map_err(err)?;
        let results = buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON,
        )
        .map_err(err)?;
        let back = buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .map_err(err)?;
        // SAFETY: plain D3D12 calls on live objects. The mapping of `upload` spans `inputs`,
        // whose bytes it takes. The list names only objects that live until `finished` returns,
        // or for good where it fails.
        let (allocator, list, fence) = unsafe {
            let kind = queue.GetDesc().Type;
            let mut p = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::copy_nonoverlapping(inputs.as_ptr(), p.cast::<u32>(), inputs.len());
            upload.Unmap(0, None);
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(kind).map_err(err)?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, kind, &allocator, &pso)
                .map_err(err)?;
            list.SetComputeRootSignature(&root);
            list.SetComputeRootShaderResourceView(0, upload.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(1, results.GetGPUVirtualAddress());
            list.Dispatch(groups as u32, 1, 1);
            // (from the state a buffer in COMMON is promoted to by the dispatch)
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&results),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            }]);
            list.CopyBufferRegion(&back, 0, &results, 0, bytes as u64);
            list.Close().map_err(err)?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            (allocator, list, fence)
        };
        if let Err(why) = finished(device, queue, &fence) {
            // The GPU may still use them: never released, once in a process's life.
            std::mem::forget((root, pso, upload, results, back, allocator, list, fence));
            return Err(why);
        }
        // SAFETY: the GPU is done with `back`, and the mapping spans its `bytes`, all written by
        // the copy.
        unsafe {
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(err)?;
            let got = std::slice::from_raw_parts(p.cast::<u32>(), inputs.len()).to_vec();
            back.Unmap(0, Some(&D3D12_RANGE::default()));
            Ok(got)
        }
    }

    /// Waits until `queue` has done what it was given, at most [`PATIENCE`].
    fn finished(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        fence: &ID3D12Fence,
    ) -> Result<(), String> {
        // SAFETY: plain D3D12 calls on live objects.
        unsafe { queue.Signal(fence, 1) }.map_err(|e| e.to_string())?;
        let start = Instant::now();
        loop {
            // SAFETY: as above. A removed device reads `u64::MAX` here.
            match unsafe { fence.GetCompletedValue() } {
                0 => {}
                u64::MAX => {
                    // SAFETY: as above.
                    let why = unsafe { device.GetDeviceRemovedReason() }.err();
                    return Err(format!("the device was removed: {why:?}"));
                }
                _ => return Ok(()),
            }
            if start.elapsed() > PATIENCE {
                return Err(format!("no answer in {} s", PATIENCE.as_secs()));
            }
            // Usually done in well under a millisecond, so without giving up the time slice first.
            if start.elapsed() < Duration::from_millis(1) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxbc::{Container, FourCC};

    /// `Lower::f16_bits` toward zero, op for op.
    fn toward_zero_bits(x: u32) -> u32 {
        let a = x & 0x7FFF_FFFF;
        let normal = a.wrapping_sub(0x3800_0000) >> 13;
        let normal = if normal >= 0x7C00 { 0x7BFF } else { normal };
        let normal = if a == 0x7F80_0000 { 0x7C00 } else { normal };
        let e = a >> 23;
        let mant = if e == 0 { 0 } else { a & 0x7F_FFFF | 0x80_0000 };
        let den = mant >> 126u32.wrapping_sub(e).min(31);
        let r = if a < 0x3880_0000 { den } else { normal };
        let r = if a > 0x7F80_0000 {
            a >> 13 & 0x3FF | 0x7E00
        } else {
            r
        };
        r | x >> 16 & 0x8000
    }

    /// `lower::host_half_toward_zero_of`, op for op, with `h` what the host's
    /// `legacyF32ToF16` gave.
    fn with_the_largest(x: u32, h: u32) -> u32 {
        let past = (x & 0x7FFF_FFFF).wrapping_sub(0x477F_E000);
        if past < 0x7F80_0000 - 0x477F_E000 {
            x >> 16 & 0x8000 | 0x7BFF
        } else {
            h
        }
    }

    /// Every f32 at a half, at a tie between two and next to either, with both signs, and a
    /// spread of all the others.
    fn all_edges() -> impl Iterator<Item = u32> {
        let edges = (0..0x7C00u32).flat_map(|h| {
            let units = |v: f32| (v / 16_777_216.0).to_bits();
            let (at, tie) = if h < 0x400 {
                (units(h as f32), units(h as f32 + 0.5))
            } else {
                (0x3800_0000 + (h << 13), 0x3800_1000 + (h << 13))
            };
            [at, tie]
                .into_iter()
                .flat_map(|x| [x.wrapping_sub(1), x, x + 1])
        });
        let signed = edges.chain(cases()).flat_map(|x| [x, x ^ 0x8000_0000]);
        signed.chain((0..=u32::MAX).step_by(1021))
    }

    #[test]
    fn the_halves_asked_for_are_the_lowerings() {
        for x in all_edges() {
            let (nearest, zero) = (u32::from(nearest_even(x)), toward_zero_bits(x));
            assert_eq!(
                nearest,
                crate::emit::lower::f16_bits_rne_model(x, false),
                "{x:#010x}"
            );
            assert_eq!(u32::from(toward_zero(x)), zero, "{x:#010x}");
            // A host that gives infinity past the largest half, or from the half's tie on, is
            // set right; so is one that never does.
            let a = x & 0x7FFF_FFFF;
            for overflow in [0x477F_E001, 0x477F_F000, 0x4780_0000, 0x7F80_0000] {
                let h = if (overflow..=0x7F80_0000).contains(&a) {
                    x >> 16 & 0x8000 | 0x7C00
                } else {
                    zero
                };
                assert_eq!(
                    with_the_largest(x, h),
                    zero,
                    "{x:#010x}, infinity from {overflow:#x}"
                );
            }
        }
    }

    /// All 2^32: 17 seconds in a release build.
    #[test]
    #[ignore = "every f32"]
    fn the_halves_asked_for_are_the_lowerings_for_every_f32() {
        for x in 0..=u32::MAX {
            assert_eq!(
                u32::from(nearest_even(x)),
                crate::emit::lower::f16_bits_rne_model(x, false),
                "{x:#010x}"
            );
            assert_eq!(u32::from(toward_zero(x)), toward_zero_bits(x), "{x:#010x}");
        }
    }

    /// A device that rounds in another way than asked, or loses a denormal or a sign, is found
    /// out by one of the values; the sign and payload of a NaN are not looked at, a number for one is.
    #[test]
    fn a_device_that_narrows_in_another_way_does_not_pass() {
        let inputs = cases();
        let answers = |of: &dyn Fn(u32) -> u32| inputs.iter().map(|&x| of(x)).collect::<Vec<u32>>();
        let (near, zero) = (
            |x| u32::from(nearest_even(x)),
            |x| u32::from(toward_zero(x)),
        );
        let nan = |x: u32| x & 0x7FFF_FFFF > 0x7F80_0000;
        assert_eq!(wrong(&inputs, &answers(&near), nearest_even), None);
        assert_eq!(wrong(&inputs, &answers(&zero), toward_zero), None);
        let one_nan = |x| if nan(x) { 0x7E00 } else { near(x) };
        assert_eq!(wrong(&inputs, &answers(&one_nan), nearest_even), None);

        assert!(wrong(&inputs, &answers(&zero), nearest_even).is_some());
        assert!(wrong(&inputs, &answers(&near), toward_zero).is_some());
        // Ties away from zero: the half of the next f32.
        let away = |x: u32| {
            if nan(x) || x & 0x7FFF_FFFF == 0x7F80_0000 {
                near(x)
            } else {
                near(x + 1)
            }
        };
        // Denormal halves lost, and those of the f32's next to them.
        let flushed = |x: u32| {
            if near(x) & 0x7C00 == 0 {
                near(x) & 0x8000
            } else {
                near(x)
            }
        };
        let unsigned = |x| near(x) & 0x7FFF;
        let no_infinity = |x| {
            if near(x) & 0x7FFF == 0x7C00 {
                near(x) - 1
            } else {
                near(x)
            }
        };
        let no_nan = |x| if nan(x) { 0x7C00 } else { near(x) };
        let dirty = |x| near(x) | 0x10000;
        for (name, of) in [
            ("away", &away as &dyn Fn(u32) -> u32),
            ("flushed", &flushed),
            ("unsigned", &unsigned),
            ("no infinity", &no_infinity),
            ("no nan", &no_nan),
            ("high bits", &dirty),
        ] {
            assert!(
                wrong(&inputs, &answers(of), nearest_even).is_some(),
                "{name}"
            );
        }
        let flushed = |x: u32| {
            if zero(x) & 0x7C00 == 0 {
                zero(x) & 0x8000
            } else {
                zero(x)
            }
        };
        let infinite = |x: u32| {
            if x & 0x7FFF_FFFF >= 0x4780_0000 {
                zero(x) & 0x8000 | 0x7C00
            } else {
                zero(x)
            }
        };
        assert!(wrong(&inputs, &answers(&flushed), toward_zero).is_some());
        assert!(wrong(&inputs, &answers(&infinite), toward_zero).is_some());
    }

    /// Only the shader with an `fptrunc` asks for native 16-bit operations: the other must run
    /// on a device without them.
    #[test]
    fn the_shaders_ask_for_what_their_conversion_needs() {
        for nearest in [true, false] {
            let code = shader(nearest);
            let c = Container::parse(&code).unwrap();
            let features = c.part(FourCC(*b"SFI0")).unwrap().data;
            let low_precision = u64::from_le_bytes(features.try_into().unwrap()) & 0x4_0000 != 0;
            assert_eq!(low_precision, nearest);
        }
        assert_eq!(cases().len(), 2 * (18 * 6 + 15));
    }
}
