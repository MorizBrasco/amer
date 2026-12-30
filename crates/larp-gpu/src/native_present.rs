//! Native present (milestone N1, `LARP_NATIVE_PRESENT=1`, 12-20).
//!
//! Today the title renders into textures of its own and `PresentX` copies
//! the one it names into a swap chain buffer (`crate::host` `present`), with
//! the flip paced by the layer's frame clock (`crate::frame`) and presents
//! that may be held behind queues (`crate::queue`). With this switch on, the
//! title's display surfaces (the textures it creates with the display heap
//! flag, its back buffers) ARE the buffers of a flip-model swap chain made
//! as many buffers as the title made: the title renders straight into them
//! and `PresentX` is `IDXGISwapChain::Present` on the buffer it names, at
//! the call. Where the title waits for the flip, the wait is on the swap
//! chain's frame latency waitable object ([`flip_wait`]).
//!
//! Surfaces the title writes as unordered access (12-20) cannot be swap chain
//! buffers (the swap chain made so failed, invalid call): they stay textures
//! of their own, the swap chain is made without that usage, and `PresentX` is
//! one GPU copy into its current buffer on the graphics queue then `Present`
//! at the call (`Host::present_copied_native`). Counted as copied-then-native.
//!
//! More than one plane (12-20, run nat112): in that copy the planes laid over
//! the first are drawn over it in the same list, blended as the copy path does
//! (`crate::planes::record`), then `Present`; counted by plane count. Pictures
//! the title writes as adopted buffers still refuse planes over them.
//!
//! What stays on the copy path (counted, [`Copied`], and said in a line):
//! more than one plane (adopted buffers only), a buffer that is not the swap chain's current one
//! (the title rotates in another order), a texture that is not one of the
//! buffers, a buffer not handed to the display, the layer's panel or a
//! saved frame over the picture, and any frame generator or upscaler.
//!
//! Off, none of this runs: no table is filled and no call changes.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// Whether the native present is asked for (`LARP_NATIVE_PRESENT=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_NATIVE_PRESENT").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "present: native (LARP_NATIVE_PRESENT=1): the title's display surfaces are the swap chain's buffers, \
                 PresentX is the swap chain's Present; LARP_PRESENT_AHEAD and LARP_PRESENT_BEHIND are not used"
            );
        }
        on
    })
}

/// The heap flag the title's back buffers are made with
/// (`D3D12_HEAP_FLAG_ALLOW_DISPLAY`).
pub(crate) const ALLOW_DISPLAY: u32 = 8;

/// The most buffers a swap chain has.
const MOST_BUFFERS: usize = 16;

/// The formats a flip-model swap chain takes, as DXGI numbers: 16-bit float
/// (10), 10-bit (24), RGBA 8-bit (28), BGRA 8-bit (87). Exactly these: a
/// typeless or sRGB surface is not taken, the swap chain's own format being
/// the one its views must name.
pub(crate) fn takes_format(format: u32) -> bool {
    matches!(format, 10 | 24 | 28 | 87)
}

/// What the layer needs of a display surface to make a swap chain of its
/// kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The host's format (a DXGI number).
    pub(crate) format: u32,
    /// The title writes it by shaders as unordered access.
    pub(crate) uav: bool,
}

/// Why a surface is not a swap chain buffer: it stays a texture of its own,
/// and its present is copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Not a single-sample 2D texture of one mip and slice that is a render
    /// target and no depth target.
    Kind,
    /// A format the swap chain does not take ([`takes_format`]).
    Format,
    /// Not one of the table's surfaces.
    Unregistered,
    /// Alone of its shape: a flip-model swap chain has two buffers at least.
    TooFew,
    /// A frame generator or upscaler is on, which present their own way.
    Feature,
    /// The swap chain could not be made.
    Failed,
    /// Made after the swap chain, or of another shape than it.
    Late,
    /// One of the shape's surfaces beyond the swap chain's most buffers.
    Spare,
}

/// Whether a texture the title creates is a candidate display surface: its
/// shape, or why not. `host_format` is the format the host makes it in.
#[allow(clippy::too_many_arguments)] // a description's own fields
pub(crate) fn surface_shape(
    dimension: u32,
    width: u64,
    height: u32,
    slices: u16,
    mips: u16,
    samples: u32,
    flags: u32,
    host_format: u32,
) -> Result<Shape, Refusal> {
    const TEXTURE_2D: u32 = 3;
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    let width = u32::try_from(width).map_err(|_| Refusal::Kind)?;
    if dimension != TEXTURE_2D
        || slices != 1
        || mips != 1
        || samples > 1
        || flags & TARGET == 0
        || flags & DEPTH != 0
        || width == 0
        || height == 0
    {
        return Err(Refusal::Kind);
    }
    if !takes_format(host_format) {
        return Err(Refusal::Format);
    }
    Ok(Shape { width, height, format: host_format, uav: flags & UNORDERED != 0 })
}

/// What a first use of a display surface does.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// The first of the swap chain's surfaces: make the swap chain with
    /// `count` buffers of `shape`; the surface is buffer `index`.
    Make { shape: Shape, count: usize, index: usize },
    /// Buffer `index` of the swap chain made.
    Member { index: usize },
    /// A texture of its own.
    Own(Refusal),
}

/// The display surfaces the title made, in the order it made them, and the
/// swap chain made of a group of them. A swap chain's buffer `i` is the
/// `i`th surface of its shape in the title's order: its first `Present`
/// shows buffer 0, as the title's first present names its first surface.
#[derive(Default)]
pub(crate) struct Registry {
    surfaces: Vec<(usize, Shape)>,
    chain: Option<Chain>,
    refused: bool,
}

struct Chain {
    shape: Shape,
    /// The surface (its address) of each buffer; 0 for one the title let go.
    members: Vec<usize>,
}

impl Registry {
    pub(crate) fn register(&mut self, at: usize, shape: Shape) {
        self.surfaces.push((at, shape));
    }

    /// The title let go of surface `at`: whether it was a buffer of the
    /// swap chain (which then stays as it is; its buffers are not made again).
    pub(crate) fn forget(&mut self, at: usize) -> bool {
        self.surfaces.retain(|&(a, _)| a != at);
        let Some(chain) = &mut self.chain else { return false };
        match chain.members.iter_mut().find(|m| **m == at) {
            Some(member) => {
                *member = 0;
                true
            }
            None => false,
        }
    }

    /// What surface `at`, being used for the first time, becomes.
    pub(crate) fn plan(&mut self, at: usize) -> Plan {
        let Some(&(_, shape)) = self.surfaces.iter().find(|&&(a, _)| a == at) else {
            return Plan::Own(Refusal::Unregistered);
        };
        if let Some(chain) = &self.chain {
            return match chain.members.iter().position(|&m| m == at) {
                Some(index) => Plan::Member { index },
                None if chain.shape == shape => Plan::Own(Refusal::Spare),
                None => Plan::Own(Refusal::Late),
            };
        }
        if self.refused {
            return Plan::Own(Refusal::Failed);
        }
        let members: Vec<usize> =
            self.surfaces.iter().filter(|&&(_, s)| s == shape).map(|&(a, _)| a).take(MOST_BUFFERS).collect();
        if members.len() < 2 {
            return Plan::Own(Refusal::TooFew);
        }
        let Some(index) = members.iter().position(|&m| m == at) else {
            return Plan::Own(Refusal::Spare);
        };
        let count = members.len();
        self.chain = Some(Chain { shape, members });
        Plan::Make { shape, count, index }
    }

    /// The swap chain [`Registry::plan`] said to make could not be made:
    /// every surface stays a texture of its own.
    pub(crate) fn failed(&mut self) {
        self.chain = None;
        self.refused = true;
    }
}

/// What one present did instead of the native one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Copied {
    /// More planes than the one (laid over it by the layer).
    Planes,
    /// A frame generator or upscaler is on.
    Feature,
    /// The layer's panel is over the picture.
    Overlay,
    /// The frame is saved or read back.
    Capture,
    /// The plane's texture is none of the swap chain's buffers.
    Foreign,
    /// It is a buffer, but not the one the swap chain presents next (the
    /// title rotates in another order).
    Order,
    /// The title's last barrier did not hand it to the display.
    NotHanded,
    /// The swap chain's size or format is not the plane's.
    Size,
}

impl Copied {
    const ALL: [Copied; 8] = [
        Copied::Planes,
        Copied::Feature,
        Copied::Overlay,
        Copied::Capture,
        Copied::Foreign,
        Copied::Order,
        Copied::NotHanded,
        Copied::Size,
    ];

    fn name(self) -> &'static str {
        match self {
            Copied::Planes => "more than one plane",
            Copied::Feature => "a generator or upscaler is on",
            Copied::Overlay => "the layer's panel is shown",
            Copied::Capture => "a frame is saved",
            Copied::Foreign => "not a swap chain buffer",
            Copied::Order => "not the next buffer",
            Copied::NotHanded => "not handed to the display",
            Copied::Size => "other size or format",
        }
    }
}

/// What a present is, as the layer knows it when it makes it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Frame {
    /// Planes laid over the first.
    pub(crate) planes_over: usize,
    pub(crate) feature: bool,
    pub(crate) overlay: bool,
    pub(crate) capture: bool,
    /// The plane's texture is in the layout the title's hand-over leaves.
    pub(crate) handed: bool,
}

/// Whether a present is native: `shown` is the swap chain buffer the plane's
/// texture is (`None`: it is none), `current` the buffer the swap chain
/// presents next. The buffer's index, or what the copy is made for.
pub(crate) fn decide(shown: Option<usize>, current: usize, frame: Frame) -> Result<usize, Copied> {
    if frame.planes_over > 0 {
        return Err(Copied::Planes);
    }
    if frame.feature {
        return Err(Copied::Feature);
    }
    if frame.overlay {
        return Err(Copied::Overlay);
    }
    if frame.capture {
        return Err(Copied::Capture);
    }
    let Some(index) = shown else { return Err(Copied::Foreign) };
    if index != current {
        return Err(Copied::Order);
    }
    if !frame.handed {
        return Err(Copied::NotHanded);
    }
    Ok(index)
}

/// Whether a present of a picture the title writes as unordered access is
/// native: the copy into the swap chain's buffer is made when the plane's
/// texture is of the buffers' size and format. (12-20, run nat112) Planes laid
/// over the first no longer refuse: the same composition the copy path makes
/// is recorded after the copy, so `frame.planes_over` is not looked at here.
pub(crate) fn decide_copied(same_shape: bool, frame: Frame) -> Result<(), Copied> {
    if frame.feature {
        return Err(Copied::Feature);
    }
    if frame.overlay {
        return Err(Copied::Overlay);
    }
    if frame.capture {
        return Err(Copied::Capture);
    }
    if !same_shape {
        return Err(Copied::Size);
    }
    Ok(())
}

/// Presents that were native by one GPU copy into the swap chain's buffer.
static COPY_NATIVE: AtomicU64 = AtomicU64::new(0);

/// Copied-then-native presents by the planes they carried: 1, 2, 3, 4 or more.
static BY_PLANES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The slot of [`BY_PLANES`] for a present of `planes` planes (0 counts as 1).
fn plane_slot(planes: usize) -> usize {
    planes.clamp(1, BY_PLANES.len()) - 1
}

/// Counts a present of a copied-then-native picture of `planes` planes.
pub(crate) fn note_copied(way: &Result<(), Copied>, planes: usize) {
    if way.is_ok() {
        COPY_NATIVE.fetch_add(1, Ordering::Relaxed);
        BY_PLANES[plane_slot(planes)].fetch_add(1, Ordering::Relaxed);
        LAST_NATIVE.store(true, Ordering::Release);
    }
    note(&way.map(|()| COPIED_INDEX));
}

/// The line's tail for the native presents by plane count (empty if none).
fn planes_text(by: &[u64]) -> String {
    let parts: Vec<String> = by
        .iter()
        .enumerate()
        .filter(|&(_, &n)| n > 0)
        .map(|(i, n)| format!("{n} with {}{} plane{}", i + 1, if i + 1 == by.len() { "+" } else { "" }, if i == 0 { "" } else { "s" }))
        .collect();
    if parts.is_empty() { String::new() } else { format!("; copied-then-native by planes: {}", parts.join(", ")) }
}

/// The index `note` is given for a present made native by a copy.
const COPIED_INDEX: usize = usize::MAX;

static NATIVE: AtomicU64 = AtomicU64::new(0);
static COPIED: [AtomicU64; Copied::ALL.len()] = [const { AtomicU64::new(0) }; Copied::ALL.len()];

/// Presents between the lines that say how many were native.
const LINE_EVERY: u64 = 600;

/// The line's text for `native` presents and `copied` (by [`Copied`]).
fn summary(native: u64, copy_native: u64, copied: &[u64], by_planes: &[u64]) -> String {
    let total = native + copy_native + copied.iter().sum::<u64>();
    let reasons: Vec<String> = Copied::ALL
        .iter()
        .zip(copied)
        .filter(|&(_, &n)| n > 0)
        .map(|(why, n)| format!("{n} {}", why.name()))
        .collect();
    format!(
        "{native} adopted and {copy_native} copied-then-native of {total} presents were native (PresentX was the swap chain's Present); refused (shown by the copy path): {}{}",
        if reasons.is_empty() { "none".to_string() } else { reasons.join(", ") },
        planes_text(by_planes)
    )
}

/// Counts a present, and says the totals at the first of each kind of copy,
/// at the first present and every [`LINE_EVERY`]th.
pub(crate) fn note(way: &Result<usize, Copied>) {
    let first_copy = match way {
        Ok(COPIED_INDEX) => None,
        Ok(_) => {
            NATIVE.fetch_add(1, Ordering::Relaxed);
            LAST_NATIVE.store(true, Ordering::Release);
            None
        }
        Err(why) => (COPIED[*why as usize].fetch_add(1, Ordering::Relaxed) == 0).then_some(*why),
    };
    static TOTAL: AtomicU64 = AtomicU64::new(0);
    let total = TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
    if first_copy.is_none() && total != 1 && total % LINE_EVERY != 0 {
        return;
    }
    let copied: Vec<u64> = COPIED.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    let by_planes: Vec<u64> = BY_PLANES.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    let line = summary(NATIVE.load(Ordering::Relaxed), COPY_NATIVE.load(Ordering::Relaxed), &copied, &by_planes);
    match first_copy {
        Some(why) => tracing::info!("present: a copy for the first time, {}: {line}", why.name()),
        None => tracing::info!("present: {line}"),
    }
}

struct State {
    registry: Registry,
    /// The swap chain's buffers, once it is made.
    buffers: Vec<ID3D12Resource>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: Mutex<State> = Mutex::new(State { registry: Registry { surfaces: Vec::new(), chain: None, refused: false }, buffers: Vec::new() });
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A display surface of the title's was made (the creation of a texture with
/// the display heap flag); `at` is its object.
pub(crate) fn register(at: usize, shape: Shape) {
    state().registry.register(at, shape);
}

/// The title let go of display surface `at`.
pub(crate) fn forget(at: usize) {
    if state().registry.forget(at) {
        tracing::warn!(
            "present: the title released a display surface that is a swap chain buffer; the swap chain keeps its \
             buffers (a change of size is not followed in this mode)"
        );
    }
}

/// The swap chain's buffer that title surface `at` is, made now with the
/// swap chain if `at` is the first used; `None`: the surface is a texture of
/// its own ([`Refusal`], said once for each kind).
pub(crate) fn adopt(at: usize) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let mut s = state();
    let refused = |why: Refusal| {
        static SAID: [AtomicBool; 8] = [const { AtomicBool::new(false) }; 8];
        if !SAID[why as usize].swap(true, Ordering::Relaxed) {
            tracing::info!(?why, "present: a display surface stays a texture of its own (said once for each reason)");
        }
    };
    match s.registry.plan(at) {
        Plan::Own(why) => {
            refused(why);
            None
        }
        // Surfaces written as unordered access are textures of their own: the
        // swap chain's buffers are the copy's target only.
        Plan::Member { index } => if COPY_MODE.load(Ordering::Acquire) { None } else { s.buffers.get(index).cloned() },
        Plan::Make { shape, count, index } => {
            if feature_on() {
                s.registry.failed();
                refused(Refusal::Feature);
                return None;
            }
            // (12-20, run nat108) A swap chain made with unordered access
            // usage failed (invalid call), so it is made without: the title's
            // surface is then copied into its buffer at each present.
            let copied = shape.uav;
            let made = Shape { uav: false, ..shape };
            // (12-20, run nat109) Known before the chain is made: in copy mode
            // the swap chain keeps no hold on its buffers, so it is made again
            // for the plane actually presented (the title makes a 4K set and a
            // 1440p set; the first made is not the one shown).
            COPY_MODE.store(copied, Ordering::Release);
            match host.native_swap_chain(made, count as u32) {
                Ok(buffers) => {
                    tracing::info!(
                        width = shape.width,
                        height = shape.height,
                        format = shape.format,
                        buffers = count,
                        copied,
                        "present: the swap chain for the title's display surfaces is made (copied: the title writes them as unordered access, so they stay textures of their own and each present copies one into the swap chain's buffer)"
                    );
                    s.buffers = if copied { Vec::new() } else { buffers };
                    if copied { None } else { s.buffers.get(index).cloned() }
                }
                Err(e) => {
                    COPY_MODE.store(false, Ordering::Release);
                    tracing::warn!(error = %e, "present: the swap chain for the title's display surfaces was not made");
                    s.registry.failed();
                    refused(Refusal::Failed);
                    None
                }
            }
        }
    }
}

/// The title's surfaces are written as unordered access: they stay textures
/// of their own and the present copies (see [`decide_copied`]).
static COPY_MODE: AtomicBool = AtomicBool::new(false);

/// (12-20) Whether the last present went through the native swap chain.
static LAST_NATIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn copy_mode() -> bool {
    COPY_MODE.load(Ordering::Acquire)
}

/// A frame generator or upscaler is on: each presents its own way.
pub(crate) fn feature_on() -> bool {
    // (12-20, run nat106) Streamline loaded is not a feature on: the native
    // swap chain is made through its factory proxy like the plain one
    // (`Host::presenter_with`), and PC games present through it natively.
    // Only a generator or upscaler that presents its own way refuses.
    // (12-20, run nat107) DLSS super resolution / DLAA (the owner's NATIVE
    // setting, in place of the title's FidelityFX pass) draws into the title's
    // own frame and presents nothing itself: it does not refuse either.
    crate::xefg::on()
        || crate::framewarp::active()
        || crate::dlssfg::generating()
}

/// Whether the swap chain is made with the frame latency waitable flag
/// ([`making`]; it must name it again at every resize).
static MADE: AtomicBool = AtomicBool::new(false);

pub(crate) fn chain_made() -> bool {
    MADE.load(Ordering::Acquire)
}

/// The swap chain's frame latency waitable object (a handle; 0 before).
static WAITABLE: AtomicUsize = AtomicUsize::new(0);

/// The swap chain for the title's surfaces is about to be made (or, with
/// `false`, was not): its flags name the waitable object ([`chain_made`]).
pub(crate) fn making(on: bool) {
    MADE.store(on, Ordering::Release);
}

/// The swap chain made for the title's surfaces has this waitable object.
pub(crate) fn publish_waitable(handle: usize) {
    WAITABLE.store(handle, Ordering::Release);
}

/// The longest a flip wait holds the title: as the real flip's
/// (`crate::frame`), so a title that waits more often than it presents is
/// never held for good.
const MOST_WAIT: Duration = Duration::from_millis(100);

/// Milliseconds a wait of `limit` holds: its own limit or [`MOST_WAIT`].
fn wait_ms(limit: Duration) -> u32 {
    limit.min(MOST_WAIT).as_millis() as u32
}

/// Frame waits that ended by [`MOST_WAIT`] with the swap chain not ready,
/// and waits made, since the start.
static WAITED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's blocking wait for the flip, on the swap chain's frame latency
/// waitable object instead of the layer's clock: it ends when the swap chain
/// can take another frame. `None`: no swap chain yet (the clock paces).
/// `Some(false)`: the title's own time-out came first; a wait held to
/// [`MOST_WAIT`] ends as met (counted).
pub(crate) fn flip_wait(limit: Duration) -> Option<bool> {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::WaitForSingleObject;
    let handle = WAITABLE.load(Ordering::Acquire);
    // (12-20, run nat109) Only while presents really go through the native
    // swap chain: with every present refused, its waitable never signalled
    // and each flip wait ran its whole limit.
    if handle == 0 || !LAST_NATIVE.load(Ordering::Acquire) {
        return None;
    }
    let ms = wait_ms(limit);
    // SAFETY: the swap chain's waitable handle, which lives as long as the
    // swap chain (never released).
    let signalled = unsafe { WaitForSingleObject(HANDLE(handle as *mut _), ms) } == WAIT_OBJECT_0;
    let n = WAITED[0].fetch_add(1, Ordering::Relaxed) + 1;
    if signalled {
        return Some(true);
    }
    if limit > MOST_WAIT {
        let cut = WAITED[1].fetch_add(1, Ordering::Relaxed) + 1;
        if cut == 1 || n % LINE_EVERY == 0 {
            tracing::info!(cut, waits = n, "present: flip waits ended by the {} ms limit with the swap chain not ready", MOST_WAIT.as_millis());
        }
        return Some(true);
    }
    Some(false)
}

/// The frames the swap chain may have in the air: the title's own latency
/// (`LARP_NATIVE_PRESENT_LATENCY`, 1 to the buffers; default 1, the title at
/// most a frame ahead as the console's flip holds it).
pub(crate) fn latency_from(asked: Option<&str>, buffers: u32) -> u32 {
    asked.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(1).clamp(1, buffers.max(1))
}

pub(crate) fn latency(buffers: u32) -> u32 {
    latency_from(std::env::var("LARP_NATIVE_PRESENT_LATENCY").ok().as_deref(), buffers)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Shape = Shape { width: 1920, height: 1080, format: 28, uav: false };
    const UI: Shape = Shape { width: 3840, height: 2160, format: 24, uav: false };

    #[test]
    fn a_display_surface_is_a_single_target_texture_in_a_format_the_swap_chain_takes() {
        assert_eq!(surface_shape(3, 1920, 1080, 1, 1, 1, 1, 28), Ok(HD));
        assert_eq!(surface_shape(3, 1920, 1080, 1, 1, 1, 1 | 4, 28).map(|s| s.uav), Ok(true));
        // A buffer, a volume, an array, mipped, multisampled, depth, no target.
        for bad in [
            surface_shape(1, 1920, 1080, 1, 1, 1, 1, 28),
            surface_shape(4, 1920, 1080, 1, 1, 1, 1, 28),
            surface_shape(3, 1920, 1080, 2, 1, 1, 1, 28),
            surface_shape(3, 1920, 1080, 1, 3, 1, 1, 28),
            surface_shape(3, 1920, 1080, 1, 1, 4, 1, 28),
            surface_shape(3, 1920, 1080, 1, 1, 1, 1 | 2, 28),
            surface_shape(3, 1920, 1080, 1, 1, 1, 0, 28),
            surface_shape(3, 0, 1080, 1, 1, 1, 1, 28),
        ] {
            assert_eq!(bad, Err(Refusal::Kind));
        }
        // sRGB (29), typeless (27), a depth format: not the swap chain's.
        for format in [29, 27, 40, 0] {
            assert_eq!(surface_shape(3, 1920, 1080, 1, 1, 1, 1, format), Err(Refusal::Format));
        }
        for format in [10, 24, 28, 87] {
            assert!(surface_shape(3, 64, 64, 1, 1, 1, 1, format).is_ok());
        }
    }

    #[test]
    fn the_swap_chain_has_a_buffer_for_each_surface_in_the_titles_order() {
        let mut r = Registry::default();
        for at in [0x10, 0x20, 0x30] {
            r.register(at, HD);
        }
        // Used in another order than made: the first used makes the chain.
        assert_eq!(r.plan(0x20), Plan::Make { shape: HD, count: 3, index: 1 });
        assert_eq!(r.plan(0x10), Plan::Member { index: 0 });
        assert_eq!(r.plan(0x30), Plan::Member { index: 2 });
        // Made later, or of another shape: a texture of its own.
        r.register(0x40, HD);
        r.register(0x50, UI);
        assert_eq!(r.plan(0x40), Plan::Own(Refusal::Spare));
        assert_eq!(r.plan(0x50), Plan::Own(Refusal::Late));
        assert_eq!(r.plan(0x99), Plan::Own(Refusal::Unregistered));
    }

    #[test]
    fn a_lone_surface_is_no_swap_chain_and_a_refused_one_makes_none() {
        let mut r = Registry::default();
        r.register(1, HD);
        assert_eq!(r.plan(1), Plan::Own(Refusal::TooFew));
        r.register(2, HD);
        assert_eq!(r.plan(2), Plan::Make { shape: HD, count: 2, index: 1 });
        r.failed();
        assert_eq!(r.plan(1), Plan::Own(Refusal::Failed));
    }

    #[test]
    fn more_surfaces_than_a_swap_chain_holds_leave_the_rest_spare() {
        let mut r = Registry::default();
        for at in 1..=18 {
            r.register(at, HD);
        }
        assert_eq!(r.plan(1), Plan::Make { shape: HD, count: 16, index: 0 });
        assert_eq!(r.plan(17), Plan::Own(Refusal::Spare));
    }

    #[test]
    fn a_surface_the_title_lets_go_leaves_the_chain_and_says_so() {
        let mut r = Registry::default();
        r.register(1, HD);
        r.register(2, HD);
        assert!(!r.forget(1));
        r.register(1, HD);
        let _ = r.plan(1);
        assert!(r.forget(2));
        assert!(!r.forget(2));
    }

    #[test]
    fn a_present_is_native_only_for_the_next_buffer_alone_and_handed_over() {
        let ok = Frame { handed: true, ..Frame::default() };
        assert_eq!(decide(Some(1), 1, ok), Ok(1));
        assert_eq!(decide(Some(0), 1, ok), Err(Copied::Order));
        assert_eq!(decide(None, 0, ok), Err(Copied::Foreign));
        assert_eq!(decide(Some(0), 0, Frame { handed: false, ..ok }), Err(Copied::NotHanded));
        assert_eq!(decide(Some(0), 0, Frame { planes_over: 1, ..ok }), Err(Copied::Planes));
        assert_eq!(decide(Some(0), 0, Frame { feature: true, ..ok }), Err(Copied::Feature));
        assert_eq!(decide(Some(0), 0, Frame { overlay: true, ..ok }), Err(Copied::Overlay));
        assert_eq!(decide(Some(0), 0, Frame { capture: true, ..ok }), Err(Copied::Capture));
        // The first reason that holds is the one counted.
        assert_eq!(decide(None, 3, Frame { planes_over: 2, overlay: true, ..ok }), Err(Copied::Planes));
    }

    #[test]
    fn the_line_says_how_many_were_native_and_why_the_rest_were_not() {
        assert_eq!(
            summary(10, 0, &[0; 8], &[0; 4]),
            "10 adopted and 0 copied-then-native of 10 presents were native (PresentX was the swap chain's Present); refused (shown by the copy path): none"
        );
        let mut copied = [0; 8];
        copied[Copied::Planes as usize] = 2;
        copied[Copied::Order as usize] = 1;
        assert_eq!(
            summary(4, 3, &copied, &[1, 2, 0, 0]),
            "4 adopted and 3 copied-then-native of 10 presents were native (PresentX was the swap chain's Present); refused (shown by the copy path): 2 more than one plane, 1 \
             not the next buffer; copied-then-native by planes: 1 with 1 plane, 2 with 2 planes"
        );
    }

    #[test]
    fn copied_presents_are_counted_by_their_plane_count() {
        assert_eq!(plane_slot(0), 0);
        assert_eq!(plane_slot(1), 0);
        assert_eq!(plane_slot(2), 1);
        assert_eq!(plane_slot(4), 3);
        assert_eq!(plane_slot(9), 3);
        assert_eq!(planes_text(&[0; 4]), "");
        assert_eq!(planes_text(&[0, 0, 0, 5]), "; copied-then-native by planes: 5 with 4+ planes");
    }

    #[test]
    fn a_copied_present_is_native_for_the_same_shape_alone() {
        let ok = Frame::default();
        assert_eq!(decide_copied(true, ok), Ok(()));
        assert_eq!(decide_copied(false, ok), Err(Copied::Size));
        // Planes over the first are composed natively now, whatever their count.
        assert_eq!(decide_copied(true, Frame { planes_over: 1, ..ok }), Ok(()));
        assert_eq!(decide_copied(true, Frame { planes_over: 3, ..ok }), Ok(()));
        assert_eq!(decide_copied(false, Frame { planes_over: 1, ..ok }), Err(Copied::Size));
        assert_eq!(decide_copied(true, Frame { feature: true, ..ok }), Err(Copied::Feature));
        assert_eq!(decide_copied(true, Frame { overlay: true, ..ok }), Err(Copied::Overlay));
        assert_eq!(decide_copied(true, Frame { capture: true, ..ok }), Err(Copied::Capture));
    }

    #[test]
    fn a_flip_wait_is_held_for_the_titles_time_but_never_past_the_limit() {
        assert_eq!(wait_ms(Duration::from_millis(16)), 16);
        assert_eq!(wait_ms(Duration::from_millis(100)), 100);
        assert_eq!(wait_ms(Duration::from_secs(60)), 100);
        assert_eq!(wait_ms(Duration::MAX), 100);
        assert_eq!(wait_ms(Duration::ZERO), 0);
    }

    #[test]
    fn the_frame_latency_is_one_unless_asked_and_never_past_the_buffers() {
        assert_eq!(latency_from(None, 3), 1);
        assert_eq!(latency_from(Some("2"), 3), 2);
        assert_eq!(latency_from(Some(" 9 "), 3), 3);
        assert_eq!(latency_from(Some("0"), 3), 1);
        assert_eq!(latency_from(Some("x"), 3), 1);
        assert_eq!(latency_from(Some("2"), 0), 1);
    }
}
