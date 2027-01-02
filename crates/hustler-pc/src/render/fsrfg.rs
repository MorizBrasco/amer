// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! AMD FSR frame generation: the second of [`crate::dlssfg`]'s two
//! generators, through AMD's runtime ([`crate::ffx`]), which runs the newest
//! version the card has (FSR 4's frame generation on the cards that have
//! it, else FSR 3.1's frame interpolation). It generates one frame to each
//! of the title's.
//!
//! It is driven by hand (`frame-interpolation-api.md`, "Dispatch frame
//! generation"): AMD's replacement swap chain is not made, since
//! [`crate::dlssfg`] shows and paces the pictures itself. The configuration
//! and the preparation name `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`
//! (the generation has no flags), which keeps the
//! context off the swap chain, as AMD's sample does where it has no
//! replacement swap chain (`fsrapirendermodule.cpp`).
//!
//! A frame of the title's is given to it by three calls, in the order FSR 4
//! requires (`frame-interpolation-ml.md`, "Call order"), all recorded at the
//! title's present on [`crate::dlssfg`]'s list, on the graphics queue
//! (no asynchronous work): the configuration; the preparation, with the
//! frame's depth, motion vectors, jitter and camera, as the title gives
//! them to its own FidelityFX upscaler; and the generation, with the
//! title's picture in and the frame before it out. The three name one
//! frame number, one more than the last frame's: any other step, or a
//! reset, starts the generation anew.
//!
//! The context is not thread-safe (`frame-interpolation-api.md`, "Thread
//! safety"): it is made, used and destroyed under [`crate::dlssfg`]'s lock
//! of its presenting side.
//!
//! DittoSR's frame generation is the same three calls on its runtime
//! ([`ffx::Library::Ditto`]), which makes a context of its own (no
//! swap chain) and answers its preparation and generation with its warp.
//! It takes FSR 3.1's preparation (`ffxDispatchDescFrameGenerationPrepare`),
//! not FSR 4's second one: the first's fields are the start of the second's,
//! so the same description is passed with the first's type, and the camera's
//! axes after them are not read.

#![allow(dead_code)]
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::core::Interface;

use super::ffx::{self, Header, OK, Resource};
#[path = "earlier_depth.rs"]
mod earlier_depth;

/// `FfxApiCreateContextFramegenerationFlags`.
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;

/// `FFX_FRAMEGENERATION_VERSION`: the headers these descriptions are from
/// (4.0.2).
const HEADERS_VERSION: u32 = (4 << 22) | 2;

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, picture: DXGI_FORMAT) -> u32 {
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (hdr(picture), HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// The swap chain's colour space is left at DXGI's default, which for a
/// half-float picture is linear scRGB: the one picture format of ours that
/// is high dynamic range.
fn hdr(picture: DXGI_FORMAT) -> bool {
    picture == DXGI_FORMAT_R16G16B16A16_FLOAT
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    /// The runtime that made it.
    library: ffx::Library,
    handle: ffx::Context,
    /// Camera-reprojected previous-frame depth + pixel-exact contact-shadow velocity pass (Darner `earlier_depth.hlsl`).
    earlier_depth: Option<earlier_depth::Pass>,
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        // Every list of ours that named the context has run (as for NGX's
        // feature, `crate::dlssfg`). The SDK's shutdown configures the
        // context off first to flush its replacement swap chain's work,
        // which there is none of here.
        // SAFETY: a context the runtime made.
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        if result != OK {
            tracing::warn!(result, generator = self.library.name(), "frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access. Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    /// Active motion-vector dimensions (usually equal to `render`).
    pub vectors_size: [u32; 2],
    /// As the title gives them to its upscaler: jitter in render pixels,
    /// the motion vectors' scale to pixels, the two plane distances in its
    /// order and the vertical field of view in radians.
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub reset: bool,
    /// The camera in the world: its position and its unit axes.
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// Clip-to-previous-clip matrix for `earlier_depth` reprojection; `None` on reset or missing camera.
    pub to_earlier: Option<[[f32; 4]; 4]>,
    /// The colour without the interface (`crate::hudless`), read by the
    /// configuration; none: the input stays empty.
    pub hudless: Option<&'a ID3D12Resource>,
}

impl Context {
    /// The runtime that made it.
    pub(crate) fn library(&self) -> ffx::Library {
        self.library
    }

    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]).
    pub(crate) fn make(
        library: ffx::Library,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        flags: u32,
    ) -> Result<Context, String> {
        let api = ffx::api(library).ok_or("no FidelityFX runtime")?;
        let mut backend = ffx::backend().ok_or("no host device")?;
        let mut version =
            CreateVersion { header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: &mut backend.header }, version: HEADERS_VERSION };
        let mut desc = CreateDesc {
            header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
            flags,
            display: size,
            max_render: render,
            format: ffx::surface_format(format),
        };
        let offered = if library == ffx::Library::Amd {
            ffx::versions(library, ffx::CREATE_FRAMEGENERATION)
        } else {
            Vec::new()
        };
        let requested = std::env::var("LARP_FSR_FG_VERSION").ok();
        let pinned = resolve_fg_version_override(library, requested.as_deref(), &offered);
        let mut handle = create_fg_context_with_fallback(library, pinned.as_ref(), &offered, |override_id| {
            let mut ov = override_id.map(|id| ffx::OverrideVersion {
                header: Header::new(ffx::OVERRIDE_VERSION),
                version: id,
            });
            backend.header.next = ov.as_mut().map_or(std::ptr::null_mut(), |o| &mut o.header);
            let mut h: ffx::Context = std::ptr::null_mut();
            // SAFETY: a chain of descriptions that live until the call returns;
            // no allocation callbacks.
            let result = unsafe { (api.create)(&mut h, &mut desc.header, std::ptr::null()) };
            backend.header.next = std::ptr::null_mut();
            if result != OK || h.is_null() {
                Err(format!("the context could not be made (FidelityFX {result})"))
            } else {
                Ok(h)
            }
        })?;
        // (DittoSR's own context answers no version query.)
        let provider = ffx::provider(library, &mut handle).unwrap_or_else(|| match library {
            ffx::Library::Amd => "?".to_owned(),
            ffx::Library::Ditto => "DittoSR".to_owned(),
        });
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        // SAFETY: a context the runtime made; it writes the usage.
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        let earlier_depth = if library == ffx::Library::Amd && earlier_depth::Pass::requested() {
            super::card::get().and_then(|card| match earlier_depth::Pass::new(&card.device) {
                Ok(p) => {
                    tracing::info!(
                        provider = %provider,
                        render = ?render,
                        "FSR FG earlier-depth reprojection active (fixes vehicle rear disocclusion & contact shadow without MV halos; LARP_FSR_FG_EARLIER_DEPTH=0 disables)"
                    );
                    Some(p)
                }
                Err(why) => {
                    tracing::warn!("FSR FG earlier-depth pass unavailable: {why}");
                    None
                }
            })
        } else {
            None
        };
        Ok(Context { library, handle, earlier_depth, next: AtomicU64::new(0), provider, memory })
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let api = ffx::api(self.library).ok_or("no FidelityFX runtime")?;
        let frame = self.next.fetch_add(1, Relaxed);
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: std::ptr::null(),
            generation_callback_context: std::ptr::null_mut(),
            enabled: true,
            allow_async: false,
            hudless: f.hudless.map_or(Resource::NONE, |t| ffx::resource(t, ffx::STATE_COMPUTE_READ)),
            flags: NO_SWAP_CHAIN,
            only_generated: false,
            rect,
            frame,
        };
        // SAFETY: a context the runtime made and a description that lives
        // until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        let vectors_scale = f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v });
        let reprojected = self.earlier_depth.as_ref().and_then(|pass| {
            // SAFETY: `list` is open; `depth`, `vectors`, and `picture` rest in NON_PIXEL_SHADER_RESOURCE.
            unsafe {
                pass.run(
                    list,
                    f.depth,
                    f.vectors,
                    f.picture,
                    f.render,
                    f.vectors_size,
                    vectors_scale,
                    f.to_earlier.as_ref(),
                    f.reset,
                )
            }
        });
        let (depth_in, vectors_in) = match reprojected.as_ref() {
            Some([d, v]) => (d, v),
            None => (f.depth, f.vectors),
        };
        let prepare = Prepare {
            header: Header::new(match self.library {
                ffx::Library::Amd => ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2,
                // The first preparation's fields: the start of this one
                // (module comment).
                ffx::Library::Ditto => ffx::DISPATCH_FRAMEGENERATION_PREPARE,
            }),
            frame,
            flags: NO_SWAP_CHAIN,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale,
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            // Match AMD's default (0.0, as in Darner `fsr_generated.rs`).
            meters: 0.0,
            depth: ffx::resource(depth_in, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(vectors_in, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        let mut outputs = [Resource::NONE; 4];
        outputs[0] = ffx::resource(f.output, ffx::STATE_UNORDERED_ACCESS);
        let hdr = hdr(f.format);
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            // scRGB's 1.0 is 80 nits: a range of 0 to 80 leaves its values
            // as they are in the runtime's linear colour.
            transfer: if hdr { TRANSFER_SCRGB } else { TRANSFER_SRGB },
            luminance: if hdr { [0.0, 80.0] } else { [0.0, 0.0] },
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

fn parse_version_tuple(name: &str) -> Vec<u32> {
    name.trim()
        .split('.')
        .map(|part| part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().unwrap_or(0))
        .collect()
}

fn version_matches(requested: &str, offered: &str) -> bool {
    let req = requested.trim();
    let off = offered.trim();
    if req.is_empty() {
        return false;
    }
    off.eq_ignore_ascii_case(req)
        || (off.len() > req.len()
            && off.get(..req.len()).is_some_and(|p| p.eq_ignore_ascii_case(req))
            && off.as_bytes().get(req.len()) == Some(&b'.'))
}

/// Resolves `LARP_FSR_FG_VERSION` against AMD's offered frame-generation providers.
/// Ignored on non-AMD runtimes (e.g. DittoSR).
fn resolve_fg_version_override(
    library: ffx::Library,
    requested: Option<&str>,
    offered: &[(u64, String)],
) -> Option<(u64, String)> {
    if library != ffx::Library::Amd {
        return None;
    }
    let req = requested.map(str::trim).filter(|s| !s.is_empty())?;
    let best = offered
        .iter()
        .filter(|(_, name)| version_matches(req, name))
        .max_by(|(_, a), (_, b)| parse_version_tuple(a).cmp(&parse_version_tuple(b)))
        .cloned();
    if let Some((id, name)) = best {
        tracing::info!(requested = req, selected = %name, id, "FSR frame generation: LARP_FSR_FG_VERSION selected provider");
        Some((id, name))
    } else {
        let list = offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
        tracing::warn!(
            requested = req,
            offered = %list,
            "FSR frame generation: LARP_FSR_FG_VERSION matched no offered provider; using runtime default"
        );
        None
    }
}

/// Returns older offered AMD FG providers in descending version order, skipping
/// the highest (default) provider already tried by an unpinned create call.
fn fallback_fg_providers(offered: &[(u64, String)]) -> Vec<(u64, String)> {
    if offered.len() <= 1 {
        return Vec::new();
    }
    let mut sorted = offered.to_vec();
    sorted.sort_by(|(_, a), (_, b)| parse_version_tuple(b).cmp(&parse_version_tuple(a)));
    sorted.into_iter().skip(1).collect()
}

/// Attempts context creation with either a pinned `LARP_FSR_FG_VERSION` provider
/// (retrying once unpinned on failure) or the runtime default (automatically
/// falling back to older offered AMD FG providers on creation failure).
fn create_fg_context_with_fallback<T, F>(
    library: ffx::Library,
    pinned: Option<&(u64, String)>,
    offered: &[(u64, String)],
    mut try_create: F,
) -> Result<T, String>
where
    F: FnMut(Option<u64>) -> Result<T, String>,
{
    if library != ffx::Library::Amd {
        return try_create(None);
    }
    if let Some((id, name)) = pinned {
        match try_create(Some(*id)) {
            Ok(ctx) => return Ok(ctx),
            Err(err) => {
                tracing::warn!(
                    provider = %name,
                    id,
                    %err,
                    "FSR frame generation: pinned LARP_FSR_FG_VERSION provider failed; retrying unpinned"
                );
                return try_create(None);
            }
        }
    }
    match try_create(None) {
        Ok(ctx) => Ok(ctx),
        Err(first_err) => {
            let fallbacks = fallback_fg_providers(offered);
            if fallbacks.is_empty() {
                return Err(first_err);
            }
            tracing::warn!(
                err = %first_err,
                "FSR frame generation: default provider failed context creation; trying older offered providers"
            );
            let mut last_err = first_err;
            for (id, name) in fallbacks {
                match try_create(Some(id)) {
                    Ok(ctx) => {
                        tracing::info!(
                            provider = %name,
                            id,
                            "FSR frame generation: fallback provider succeeded"
                        );
                        return Ok(ctx);
                    }
                    Err(err) => {
                        tracing::warn!(provider = %name, id, %err, "FSR frame generation: fallback provider failed");
                        last_err = err;
                    }
                }
            }
            Err(last_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_fg_version_override_picks_newest_matching_amd_provider() {
        let offered = vec![
            (1, "2.3.4".to_owned()),
            (2, "3.1.4".to_owned()),
            (3, "3.1.6".to_owned()),
            (4, "4.0.1".to_owned()),
            (5, "4.1.2".to_owned()),
        ];

        assert_eq!(
            resolve_fg_version_override(ffx::Library::Amd, Some("3.1"), &offered),
            Some((3, "3.1.6".to_owned()))
        );
        assert_eq!(
            resolve_fg_version_override(ffx::Library::Amd, Some("4"), &offered),
            Some((5, "4.1.2".to_owned()))
        );
        assert_eq!(
            resolve_fg_version_override(ffx::Library::Amd, Some("4.0.1"), &offered),
            Some((4, "4.0.1".to_owned()))
        );
        // Must not match "3.1" against "3.10.0" or unknown prefix
        assert_eq!(
            resolve_fg_version_override(ffx::Library::Amd, Some("3.1"), &[(9, "3.10.0".to_owned())]),
            None
        );
        assert_eq!(
            resolve_fg_version_override(ffx::Library::Amd, Some("9.9"), &offered),
            None
        );
        // Non-AMD runtimes ignore LARP_FSR_FG_VERSION
        assert_eq!(
            resolve_fg_version_override(ffx::Library::Ditto, Some("3.1"), &offered),
            None
        );
    }

    #[test]
    fn create_fg_context_falls_back_from_default_to_older_providers_in_order() {
        let offered = vec![
            (10, "2.3.4".to_owned()),
            (30, "4.0.1".to_owned()),
            (20, "3.1.6".to_owned()),
        ];
        let mut tried = Vec::new();
        let res = create_fg_context_with_fallback(ffx::Library::Amd, None, &offered, |ov| {
            tried.push(ov);
            match ov {
                None => Err("FidelityFX 6".to_owned()),
                Some(20) => Ok("ctx-3.1.6"),
                other => Err(format!("unexpected {other:?}")),
            }
        });
        assert_eq!(res.as_deref(), Ok("ctx-3.1.6"));
        // Default (None) failed -> tried 3.1.6 (id 20) next and succeeded.
        assert_eq!(tried, vec![None, Some(20)]);
    }

    #[test]
    fn create_fg_context_pinned_override_retries_unpinned_on_failure() {
        let offered = vec![(20, "3.1.6".to_owned()), (30, "4.0.1".to_owned())];
        let pinned = (30, "4.0.1".to_owned());
        let mut tried = Vec::new();
        let res = create_fg_context_with_fallback(ffx::Library::Amd, Some(&pinned), &offered, |ov| {
            tried.push(ov);
            match ov {
                Some(30) => Err("FidelityFX 6".to_owned()),
                None => Ok("ctx-default"),
                _ => Err("other".to_owned()),
            }
        });
        assert_eq!(res.as_deref(), Ok("ctx-default"));
        assert_eq!(tried, vec![Some(30), None]);
    }

    #[test]
    #[ignore = "requires hardware D3D12 GPU + LARP_FSR_PATH pointing to AMD FidelityFX 3.1 DLLs"]
    fn live_fsr31_driving_scene_ab_on_gpu() {
        use std::mem::ManuallyDrop;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        fn f32_to_f16(v: f32) -> u16 {
            let b = v.to_bits();
            let sign = ((b >> 16) & 0x8000) as u16;
            let exp = ((b >> 23) & 0xff) as i32;
            let frac = b & 0x7f_ffff;
            if exp == 0 {
                return sign;
            }
            let e = exp - 127 + 15;
            if e <= 0 {
                return sign;
            }
            if e >= 31 {
                return sign | 0x7c00;
            }
            sign | ((e as u16) << 10) | ((frac >> 13) as u16)
        }

        crate::render::card::make().ok();
        let card = crate::render::card::get().expect("hardware D3D12 card");
        let device = &card.device;
        let queue = &card.graphics;
        ffx::prepare(ffx::Library::Amd).expect("ffx::prepare(Amd) — set LARP_FSR_PATH");

        let (dw, dh) = (1920u32, 1080u32);
        let (rw, rh) = (1120u32, 624u32);
        let pic_pitch = (dw * 4).next_multiple_of(256);
        let dep_pitch = (rw * 4).next_multiple_of(256);
        let mv_pitch = (rw * 4).next_multiple_of(256);

        let make_tex = |w: u32, h: u32, fmt: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, init: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    init,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };
        let make_buf = |bytes: u64, ty: D3D12_HEAP_TYPE, st: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    st,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };

        // Real 3D perspective driving scene (matches Darner `fsr_generated_tests::Road`):
        // camera drives forward 2.0 m/frame above a flat striped asphalt road, with a
        // stationary blue car 5.0 m ahead and a dark underbody contact shadow on the road
        // carrying fast road MV.
        const CAM_HIGH: f32 = 1.6;
        const PLANES: [f32; 2] = [10_000.0, 0.15];
        const FOV_DEG: f32 = 50.0;
        const ASPECT: f32 = 16.0 / 9.0;
        let tan_half = (FOV_DEG.to_radians() / 2.0).tan();
        let make_view = |z_cam: f32| -> crate::render::framegen::View {
            let fov = f64::from(FOV_DEG.to_radians());
            let aspect = f64::from(ASPECT);
            let near = f64::from(PLANES[1]);
            let far = f64::from(PLANES[0]);
            let sx = 1.0 / ((fov / 2.0).tan() * aspect);
            let sy = 1.0 / (fov / 2.0).tan();
            let a = near / (far - near);
            let b = near * far / (far - near);
            crate::render::framegen::View {
                to_world: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, f64::from(CAM_HIGH), f64::from(z_cam), 1.0]],
                from_world: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, -f64::from(CAM_HIGH), -f64::from(z_cam), 1.0]],
                to_clip: [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]],
                from_clip: [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]],
                near: PLANES[1],
                far: PLANES[0],
                fov: FOV_DEG.to_radians(),
                aspect: ASPECT,
            }
        };
        let depth_of = |far: f32| -> f32 { (PLANES[1] * PLANES[0] / far - PLANES[1]) / (PLANES[0] - PLANES[1]) };
        let classify = |u: f32, v: f32| -> (u8, f32) {
            let right = (u * 2.0 - 1.0) * tan_half * ASPECT;
            let up = (1.0 - v * 2.0) * tan_half;
            let car_x = (right * 5.0).abs() < 1.0;
            let car_y = CAM_HIGH + up * 5.0;
            if car_x && (0.35..1.25).contains(&car_y) {
                return (1, 5.0); // stationary blue car
            }
            if up > -0.01 {
                return (0, PLANES[0]); // blue sky
            }
            let far = -CAM_HIGH / up;
            // Contact shadow projected onto the road just below the rear bumper (moves with car!).
            if car_x && (0.20..0.35).contains(&car_y) {
                (2, far)
            } else {
                (3, far) // static sunlit road
            }
        };

        let run_case = |label: &str, use_earlier_depth: bool| {
            let fl = flags(true, false, false, DXGI_FORMAT_R8G8B8A8_UNORM);
            let mut ctx = Context::make(ffx::Library::Amd, [dw, dh], DXGI_FORMAT_R8G8B8A8_UNORM, [rw, rh], fl).expect("fsrfg Context::make");
            if !use_earlier_depth {
                ctx.earlier_depth = None;
            }
            let pic = make_tex(dw, dh, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
            let dep = make_tex(rw, rh, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_COMMON);
            let mvt = make_tex(rw, rh, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
            let out_tex = make_tex(dw, dh, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

            let up_pic = make_buf(u64::from(pic_pitch * dh), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let up_dep = make_buf(u64::from(dep_pitch * rh), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let up_mv = make_buf(u64::from(mv_pitch * rh), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let rb_out = make_buf(u64::from(pic_pitch * dh), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

            // Depth & MV are identical on every steady-speed frame (2.0 m/frame forward).
            unsafe {
                let (mut pd, mut pm) = (std::ptr::null_mut(), std::ptr::null_mut());
                up_dep.Map(0, None, Some(&mut pd)).unwrap();
                up_mv.Map(0, None, Some(&mut pm)).unwrap();
                let ds = std::slice::from_raw_parts_mut(pd.cast::<u8>(), (dep_pitch * rh) as usize);
                let ms = std::slice::from_raw_parts_mut(pm.cast::<u8>(), (mv_pitch * rh) as usize);
                for y in 0..rh {
                    for x in 0..rw {
                        let u = (x as f32 + 0.5) / rw as f32;
                        let v = (y as f32 + 0.5) / rh as f32;
                        let (kind, far) = classify(u, v);
                        let z = depth_of(far);
                        // Static road (and road-projected contact shadow!) carry true road MV; car & sky carry 0.
                        let mv = if kind == 2 || kind == 3 {
                            let was = far + 2.0;
                            [(u - 0.5) * (far / was - 1.0) * rw as f32, (v - 0.5) * (far / was - 1.0) * rh as f32]
                        } else {
                            [0.0, 0.0]
                        };
                        let doff = (y * dep_pitch + x * 4) as usize;
                        let moff = (y * mv_pitch + x * 4) as usize;
                        ds[doff..doff + 4].copy_from_slice(&z.to_le_bytes());
                        ms[moff..moff + 2].copy_from_slice(&f32_to_f16(mv[0]).to_le_bytes());
                        ms[moff + 2..moff + 4].copy_from_slice(&f32_to_f16(mv[1]).to_le_bytes());
                    }
                }
                up_dep.Unmap(0, None);
                up_mv.Unmap(0, None);
            }

            let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
            let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.unwrap();
            unsafe { list.Close().unwrap() };
            let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
            let mut fv = 0u64;

            let transition = |r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: unsafe { std::mem::transmute_copy(r) },
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            let copy_up = |l: &ID3D12GraphicsCommandList, src: &ID3D12Resource, dst: &ID3D12Resource, w: u32, h: u32, pitch: u32, fmt: DXGI_FORMAT| unsafe {
                let mut s = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(src.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                let mut d = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(dst.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                l.CopyTextureRegion(&d, 0, 0, 0, &s, None);
                ManuallyDrop::drop(&mut s.pResource);
                ManuallyDrop::drop(&mut d.pResource);
            };

            let mut d3d_errors = 0u32;
            for frame_idx in 0..5u32 {
                let travel = frame_idx as f32 * 2.0;
                unsafe {
                    let mut pp = std::ptr::null_mut();
                    up_pic.Map(0, None, Some(&mut pp)).unwrap();
                    let ps = std::slice::from_raw_parts_mut(pp.cast::<u8>(), (pic_pitch * dh) as usize);
                    for y in 0..dh {
                        for x in 0..dw {
                            let u = (x as f32 + 0.5) / dw as f32;
                            let v = (y as f32 + 0.5) / dh as f32;
                            let (kind, far) = classify(u, v);
                            let rgba = match kind {
                                1 => [50u8, 55, 220, 255],   // bright blue car body
                                2 => [18u8, 18, 18, 255],    // dark underbody contact shadow
                                3 => {
                                    let stripe = (((far + travel) * 3.0).sin() * 14.0) as i32;
                                    let g = (132 + stripe).clamp(90, 180) as u8;
                                    [g, g, g, 255]
                                }
                                _ => [100u8, 150, 220, 255], // clear blue sky
                            };
                            let off = (y * pic_pitch + x * 4) as usize;
                            ps[off..off + 4].copy_from_slice(&rgba);
                        }
                    }
                    up_pic.Unmap(0, None);

                    alloc.Reset().unwrap();
                    list.Reset(&alloc, None).unwrap();
                    list.ResourceBarrier(&[
                        transition(&pic, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                        transition(&dep, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                        transition(&mvt, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                    ]);
                    copy_up(&list, &up_pic, &pic, dw, dh, pic_pitch, DXGI_FORMAT_R8G8B8A8_UNORM);
                    copy_up(&list, &up_dep, &dep, rw, rh, dep_pitch, DXGI_FORMAT_R32_FLOAT);
                    copy_up(&list, &up_mv, &mvt, rw, rh, mv_pitch, DXGI_FORMAT_R16G16_FLOAT);
                    list.ResourceBarrier(&[
                        transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                        transition(&dep, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                        transition(&mvt, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    ]);

                    let now_view = make_view(-travel);
                    let prev_view = make_view(-(travel - 2.0));
                    let f = Frame {
                        swap_chain: std::ptr::null_mut(),
                        depth: &dep,
                        vectors: &mvt,
                        picture: &pic,
                        output: &out_tex,
                        size: [dw, dh],
                        format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        render: [rw, rh],
                        vectors_size: [rw, rh],
                        jitter: [0.0, 0.0],
                        vectors_scale: [1.0, 1.0],
                        planes: PLANES,
                        fov: FOV_DEG.to_radians(),
                        frame_ms: 34.0,
                        reset: frame_idx == 0,
                        position: [0.0, CAM_HIGH, -travel],
                        up: [0.0, 1.0, 0.0],
                        right: [1.0, 0.0, 0.0],
                        forward: [0.0, 0.0, -1.0],
                        to_earlier: (frame_idx > 0).then(|| now_view.to_earlier(&prev_view)),
                        hudless: None,
                    };
                    ctx.generate(&list, &f).expect("fsrfg generate");
                    list.ResourceBarrier(&[
                        transition(&pic, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                        transition(&dep, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                        transition(&mvt, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                    ]);
                    if frame_idx == 4 {
                        list.ResourceBarrier(&[transition(&out_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                        let mut s = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: ManuallyDrop::new(Some(out_tex.clone())),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                        };
                        let mut d = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: ManuallyDrop::new(Some(rb_out.clone())),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: 0,
                                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: dw, Height: dh, Depth: 1, RowPitch: pic_pitch },
                                },
                            },
                        };
                        list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
                        ManuallyDrop::drop(&mut s.pResource);
                        ManuallyDrop::drop(&mut d.pResource);
                    }
                    if let Ok(iq) = device.cast::<ID3D12InfoQueue>() {
                        let n = iq.GetNumStoredMessages();
                        for i in 0..n {
                            let mut len = 0usize;
                            let _ = iq.GetMessage(i, None, &mut len);
                            if len > 0 {
                                let mut buf = vec![0u8; len];
                                if iq.GetMessage(i, Some(buf.as_mut_ptr().cast()), &mut len).is_ok() {
                                    let msg = &*(buf.as_ptr().cast::<D3D12_MESSAGE>());
                                    let text = std::slice::from_raw_parts(msg.pDescription, msg.DescriptionByteLength);
                                    if matches!(msg.Severity, D3D12_MESSAGE_SEVERITY_ERROR | D3D12_MESSAGE_SEVERITY_CORRUPTION) {
                                        d3d_errors += 1;
                                    }
                                    println!("D3D12[{label} f{frame_idx}]: {}", String::from_utf8_lossy(text));
                                }
                            }
                        }
                        iq.ClearStoredMessages();
                    }
                    list.Close().unwrap();
                    let cl: ID3D12CommandList = list.cast().unwrap();
                    queue.ExecuteCommandLists(&[Some(cl)]);
                    fv += 1;
                    queue.Signal(&fence, fv).unwrap();
                    while fence.GetCompletedValue() < fv {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }

            unsafe {
                let mut p_out = std::ptr::null_mut();
                rb_out.Map(0, None, Some(&mut p_out)).unwrap();
                let out = std::slice::from_raw_parts(p_out.cast::<u8>(), (pic_pitch * dh) as usize);
                let px = |x: u32, y: u32| -> [u8; 4] {
                    let o = (y * pic_pitch + x * 4) as usize;
                    [out[o], out[o + 1], out[o + 2], out[o + 3]]
                };
                // Car ends around y=830, contact shadow ends around y=865; inspect open road below (y=880..1020).
                let mut blue_ghost_px = 0u32;
                let mut dark_trail_px = 0u32;
                let mut min_behind_luma = 255i32;
                for y in 880..1020 {
                    for x in 720..1200 {
                        let c = px(x, y);
                        let bleed = i32::from(c[2]) - i32::from(c[0]);
                        let luma = (i32::from(c[0]) + i32::from(c[1]) + i32::from(c[2])) / 3;
                        min_behind_luma = min_behind_luma.min(luma);
                        if bleed > 25 {
                            blue_ghost_px += 1;
                        }
                        if luma < 85 {
                            dark_trail_px += 1;
                        }
                    }
                }
                let car = px(960, 720);
                let sky = px(960, 120);
                rb_out.Unmap(0, None);
                println!(
                    "FSR31 [{label}]: vram={} MiB | car={car:?} | sky={sky:?} | behind_car: blue_ghost_px={blue_ghost_px}, dark_trail_px={dark_trail_px}, min_luma={min_behind_luma} | d3d_err={d3d_errors}",
                    ctx.memory >> 20
                );
                assert_eq!(d3d_errors, 0, "[{label}] D3D12 Debug Layer reported {d3d_errors} errors");
                if use_earlier_depth {
                    assert!(car[2] > 180 && car[0] < 80, "[{label}] car body corrupted: {car:?}");
                    assert!(sky[2] > 180 && sky[1] > 120, "[{label}] sky turned dark/black: {sky:?}");
                    assert_eq!(blue_ghost_px, 0, "[{label}] car blue ghost leaked onto road ({blue_ghost_px} px)");
                    assert!(dark_trail_px < 1000, "[{label}] contact shadow leaked onto road ({dark_trail_px} px, min_luma={min_behind_luma})");
                }
                (blue_ghost_px, dark_trail_px)
            }
        };

        let (off_blue, off_dark) = run_case("1: earlier_depth=OFF (baseline)", false);
        let (on_blue, on_dark) = run_case("2: earlier_depth=ON (Darner)", true);
        println!("FSR31 A/B SUMMARY: blue_ghost {off_blue} -> {on_blue} | dark_trail {off_dark} -> {on_dark}");
        assert!(off_blue > 1000 && on_blue == 0, "earlier_depth must eliminate blue rear-bumper ghost ({off_blue} -> {on_blue})");
        assert!(on_dark * 20 < off_dark, "earlier_depth must cut contact-shadow trail by >95% ({off_dark} -> {on_dark})");
    }
}
