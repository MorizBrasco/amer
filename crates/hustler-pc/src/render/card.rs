// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The card this renderer draws with (`docs/PC_RENDER.md`, "The card"): which one, what it has to be able to do, its device.
//!
//! A console has one chip, and the game was built for it. A PC has any card or several, so what the game takes for granted is asked here, once and
//! before anything is made: a card that is not enough is named together with all it lacks.
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR};

use super::{crash, driver_profile, nvapi, sampler_places};
use crate::d3d::err;

/// What this renderer cannot do without, as far as a device says it can.
#[derive(Clone, Copy, Debug, Default)]
struct Can {
    /// Shader models, 0x66 and so on; the tiers of the rest.
    model: i32,
    binding: i32,
    tiles: i32,
    mesh: i32,
    rays: i32,
    barriers: bool,
    in_place: bool,
}

/// What the device says about one group of what it can; noughts if it does not know the group.
///
/// # Safety
/// `T` is the structure for `group`.
unsafe fn asked<T: Default>(device: &ID3D12Device, group: D3D12_FEATURE) -> T {
    let mut said = T::default();
    // SAFETY: the caller's: a structure of the size the query writes.
    let known = unsafe { device.CheckFeatureSupport(group, (&raw mut said).cast(), size_of::<T>() as u32) }.is_ok();
    if known { said } else { T::default() }
}

impl Can {
    fn of(device: &ID3D12Device) -> Can {
        // (This one says how much of what it is asked for there is.)
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        // SAFETY: plain queries, each with the structure it is for.
        unsafe {
            let known = device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32).is_ok();
            let plain: D3D12_FEATURE_DATA_D3D12_OPTIONS = asked(device, D3D12_FEATURE_D3D12_OPTIONS);
            Can {
                model: if known { model.HighestShaderModel.0 } else { 0 },
                binding: plain.ResourceBindingTier.0,
                tiles: plain.TiledResourcesTier.0,
                mesh: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>(device, D3D12_FEATURE_D3D12_OPTIONS7).MeshShaderTier.0,
                rays: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>(device, D3D12_FEATURE_D3D12_OPTIONS5).RaytracingTier.0,
                barriers: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>(device, D3D12_FEATURE_D3D12_OPTIONS12).EnhancedBarriersSupported.as_bool(),
                in_place: in_place(device) != InPlace::No,
            }
        }
    }

    fn lacks(&self) -> Vec<&'static str> {
        [
            (self.model >= D3D_SHADER_MODEL_6_6.0, "programs of shader model 6.6"),
            (self.binding >= D3D12_RESOURCE_BINDING_TIER_3.0, "room for a million views at once (resource binding tier 3)"),
            (self.tiles >= D3D12_TILED_RESOURCES_TIER_2.0, "memory filled in piece by piece (tiled resources tier 2)"),
            (self.mesh >= D3D12_MESH_SHADER_TIER_1.0, "mesh shaders"),
            (self.rays >= D3D12_RAYTRACING_TIER_1_1.0, "ray tracing out of ordinary programs (DXR 1.1)"),
            (self.barriers, "enhanced barriers"),
            (self.in_place, "memory the processor writes in place (turn Resizable BAR on in the computer's firmware; cards that are not NVIDIA's also need Windows 11 24H2)"),
        ]
        .into_iter()
        .filter(|(can, _)| !can)
        .map(|(_, what)| what)
        .collect()
    }
}

/// The card's device and the queue for graphics, once [`make`] has made them, and the bytes of memory it has.
pub(super) struct Card {
    pub(super) device: ID3D12Device,
    pub(super) graphics: ID3D12CommandQueue,
    pub(super) name: String,
    pub(super) memory: u64,
    pub(super) vendor: u32,
    pub(super) driver: u64,
    pub(super) blackwell: bool,
    /// (Kept, so that the samplers keep their places.)
    _samplers: Vec<ID3D12RootSignature>,
}

static CARD: OnceLock<Card> = OnceLock::new();

pub(super) fn get() -> Option<&'static Card> {
    CARD.get()
}

/// Dedicated VRAM reported by the active adapter in bytes (0 before card init).
pub(crate) fn dedicated_memory() -> u64 {
    get().map_or(0, |c| c.memory)
}

/// What this process has of the card's own memory, and how much of it Windows gives it (beyond that, some of it is put away elsewhere).
pub(super) fn memory_used() -> Option<[u64; 2]> {
    memory_of(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)
}

/// Whether this card has `<= 6,800 MiB` of dedicated VRAM (4 GB / 6 GB laptops and GPUs).
/// Cards with `>= 8 GB` (or unit tests with no initialized global `Card`) return `false` and keep stock pools.
pub(crate) fn is_tight() -> bool {
    get().is_some_and(|c| c.memory > 0 && c.memory <= 6_800 << 20)
}

/// Whether this card is a 4 GB class GPU (`< 5 GiB` dedicated VRAM).
/// Returns `false` on 6 GB+ cards and in unit tests so 6 GB+ behavior is 100% unchanged.
pub(crate) fn is_4gb() -> bool {
    get().is_some_and(|c| c.memory > 0 && c.memory < (5 << 30))
}

/// Whether this card should share its alias pool and halve 4K UI targets at `<= 1080p`
/// (`<= 9,600 MiB` dedicated VRAM — covers 4 GB, 6 GB, and 8 GB GPUs; leaves 10 GB+ untouched).
pub(crate) fn share_pool() -> bool {
    get().is_some_and(|c| c.memory > 0 && c.memory <= 9_600 << 20)
}

/// Whether the active graphics adapter is an NVIDIA GPU (`vendor == 0x10DE`).
pub(crate) fn is_nvidias() -> bool {
    get().is_some_and(|c| c.vendor == driver_profile::NVIDIA)
}

/// Vendor ID and packed DXGI UMD driver version (`w0.w1.w2.w3`) of the active adapter.
pub(super) fn vendor_and_driver() -> Option<(u32, u64)> {
    get().map(|c| (c.vendor, c.driver))
}

/// So much of what Windows gives us is left free, or the card's memory is short.
/// Whether the active graphics adapter is an NVIDIA RTX 50 (Blackwell) GPU.
pub(super) fn is_blackwell() -> bool {
    get().is_some_and(|c| c.blackwell)
}

const SHORT: u64 = 768 << 20;
const SHORT_TIGHT: u64 = 384 << 20;
static IS_SHORT: AtomicBool = AtomicBool::new(false);
static WAS_SHORT: AtomicBool = AtomicBool::new(false);

fn short_margin() -> u64 {
    if is_tight() { SHORT_TIGHT } else { SHORT }
}

/// A frame ended: whether the card's memory is short is looked at anew, adaptive streaming pressure steps, and the elastic streamed budget ticks.
pub(super) fn look() {
    let now = Instant::now();
    let mem = memory_used();
    super::governor::frame(now, mem);
    let eff = mem.map(super::governor::effective_memory);
    let short = eff.is_some_and(|[used, room]| used + short_margin() > room);
    if short {
        WAS_SHORT.store(true, Relaxed);
    }
    IS_SHORT.store(short, Relaxed);
    if let Some([used, room]) = eff {
        crate::engine::pressure::tick(used, room);
        crate::system::streamed::tick_with(used, room, super::governor::demoted_bytes());
    }
}

/// Whether the card's memory is short: what is only kept for the next one who might want it goes back at once then.
pub(super) fn short() -> bool {
    IS_SHORT.load(Relaxed)
}

/// Whether the card's memory has been short at any point since the renderer started.
pub(super) fn was_short() -> bool {
    WAS_SHORT.load(Relaxed)
}

/// What is kept for so long with nothing in it is not wanted any more.
const KEPT: Duration = Duration::from_secs(5);

/// Whether memory nothing has been in since then goes back to the card. (By the clock and not by frames alone: those are longest when there is not
/// enough memory.)
pub(super) fn is_done_with(since: Instant) -> bool {
    short() || super::governor::urgent() || since.elapsed() >= KEPT
}

/// Who makes memory of the card that the processor writes in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InPlace {
    /// Windows (11, from 24H2 on).
    Windows,
    /// NVIDIA's driver, where Windows cannot ([`nvapi`]). `LARP_CVV=0` does without, `LARP_CVV=1` takes it also where Windows can (to try it).
    Driver,
    No,
}

/// Asked once for each card.
pub(super) fn in_place(device: &ID3D12Device) -> InPlace {
    static KNOWN: Mutex<BTreeMap<(i32, u32), InPlace>> = Mutex::new(BTreeMap::new());
    // SAFETY: plain queries, with the structure they are for.
    let (luid, windows) = unsafe {
        let said = asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device, D3D12_FEATURE_D3D12_OPTIONS16);
        (device.GetAdapterLuid(), said.GPUUploadHeapSupported.as_bool())
    };
    let chosen = std::env::var("LARP_CVV").unwrap_or_default();
    *KNOWN.lock().unwrap_or_else(PoisonError::into_inner).entry((luid.HighPart, luid.LowPart)).or_insert_with(|| {
        match chosen.trim() {
            "1" if nvapi::works(device) => InPlace::Driver,
            _ if windows => InPlace::Windows,
            "0" | "1" => InPlace::No,
            _ if nvapi::works(device) => InPlace::Driver,
            _ => InPlace::No,
        }
    })
}

/// This memory of the card's is to stay there when there is not enough for everybody. Windows puts away what counts least, and what it put away lies
/// in ordinary memory then, which the card reads fifty times slower, long after there is room again. By itself it holds textures that are drawn to
/// above all the rest; what a frame cannot do without comes to them or above them (`above`), and the textures of the files are the first to go.
pub(super) fn stays(device: &ID3D12Device, heap: &ID3D12Heap, above: bool) {
    let how = if above { D3D12_RESIDENCY_PRIORITY_MAXIMUM } else { D3D12_RESIDENCY_PRIORITY_HIGH };
    // SAFETY: a live heap; both lists live for the call. (If it fails the heap counts as others do.)
    let _ = unsafe { device.cast::<ID3D12Device1>().and_then(|d| d.SetResidencyPriority(1, &heap.cast().ok(), &how)) };
}

/// The bytes in the card's memory, how many there is room for, and how many lie beside it: ordinary memory the card reads, slowly. Some are there on
/// purpose, and what was put away for want of room comes on top.
pub(super) fn memory() -> Option<[u64; 3]> {
    let ([used, room], [beside, _]) = (memory_used()?, memory_of(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?);
    Some([used, room, beside])
}

/// Current usage and budget for `LOCAL` and `NON_LOCAL` segments (`[[local_used, local_room], [beside_used, non_local_room]]`).
pub(super) fn groups() -> Option<[[u64; 2]; 2]> {
    Some([memory_of(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)?, memory_of(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?])
}

/// Whether the card shares system memory (`UMA`, or DXGI exposes no separate non-local segment).
/// BIOS-carveout APUs report a non-zero dedicated carveout alongside `non_local_room == 0`.
pub(super) fn shares_memory(uma: bool, groups: Option<[[u64; 2]; 2]>) -> bool {
    uma || groups.is_some_and(|[_, [_, non_local_room]]| non_local_room == 0)
}

pub(super) fn is_uma() -> bool {
    let uma = get().is_some_and(|card| {
        // SAFETY: plain query for node 0 into `D3D12_FEATURE_DATA_ARCHITECTURE1`.
        unsafe { asked::<D3D12_FEATURE_DATA_ARCHITECTURE1>(&card.device, D3D12_FEATURE_ARCHITECTURE1) }.UMA.as_bool()
    });
    shares_memory(uma, groups())
}

/// The same in a few words, for the log.
pub(super) fn memory_line([used, room, beside]: [u64; 3]) -> String {
    let strayed = super::strayed::bytes();
    let moved = if strayed < super::strayed::WORTH_A_WORD { String::new() } else { format!(" ({} MiB of the card's moved out by Windows)", strayed >> 20) };
    let wddm = super::governor::line().map_or_else(String::new, |line| format!("; {line}"));
    format!("{} of {} MiB on the card, {} beside it{moved}{wddm}", used >> 20, room >> 20, beside >> 20)
}

/// What this process has of one kind of memory, and what Windows gives it.
fn memory_of(kind: DXGI_MEMORY_SEGMENT_GROUP) -> Option<[u64; 2]> {
    static ADAPTER: OnceLock<Option<IDXGIAdapter3>> = OnceLock::new();
    let device = &get()?.device;
    // SAFETY: plain creations and questions.
    let adapter = ADAPTER.get_or_init(|| unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()
    });
    let mut said = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: as above.
    unsafe { adapter.as_ref()?.QueryVideoMemoryInfo(0, kind, &mut said) }.ok()?;
    Some([said.CurrentUsage, said.Budget])
}

/// The cards of this PC, the one Windows (or the player, in its settings) wants for a game first.
fn cards() -> Result<Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)>, String> {
    // SAFETY: plain creations and queries.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err("the list of graphics cards"))?;
        let all = (0..).map_while(|i| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok());
        Ok(all
            .filter_map(|card| card.GetDesc1().ok().map(|said| (card, said)))
            // (Windows lists a program that draws on the processor among them.)
            .filter(|(_, said)| said.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            .collect())
    }
}

/// What is to watch over the device has to be there before it: the debug layer (`LARP_D3D12_DEBUG`) and the record of what the card was at when
/// it stopped (`LARP_D3D12_DRED`, [`crash`]). Both cost speed.
fn watched() {
    // SAFETY: plain calls, before there is a device.
    unsafe {
        if std::env::var_os("LARP_D3D12_DEBUG").is_some() {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "PC renderer: there is no debug layer of Direct3D on this PC (LARP_D3D12_DEBUG)"),
            }
        }
        if crash::watched() {
            let mut record: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            match D3D12GetDebugInterface(&mut record) {
                Ok(()) => record.iter().for_each(|r| {
                    if crash::on() {
                        r.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                    }
                    r.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }),
                Err(e) => tracing::warn!(error = %e, "PC renderer: there is no record of what the card does (LARP_D3D12_DRED)"),
            }
        }
    }
}

/// A message of the debug layer's without its numbers: one says the same of many objects.
fn kind(text: &str) -> String {
    let number = |word: &str| word.starts_with("0x") || word.bytes().all(|c| c.is_ascii_digit());
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !number(word)).collect::<Vec<_>>().join(" ")
}

/// What the debug layer says goes into the log: what it says of many objects for the first two of them, and so many different things at the most.
fn hear(device: &ID3D12Device) {
    const TIMES: usize = 2;
    const KINDS: usize = 500;
    unsafe extern "system" fn said(_: D3D12_MESSAGE_CATEGORY, severity: D3D12_MESSAGE_SEVERITY, id: D3D12_MESSAGE_ID, text: PCSTR, _: *mut c_void) {
        static HEARD: Mutex<BTreeMap<(i32, String), usize>> = Mutex::new(BTreeMap::new());
        if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
            return;
        }
        // SAFETY: the layer's text, there until this returns.
        let text = unsafe { text.to_string() }.unwrap_or_default();
        let mut heard = HEARD.lock().unwrap_or_else(PoisonError::into_inner);
        let kinds = heard.len();
        let times = heard.entry((id.0, kind(&text))).or_default();
        *times += 1;
        if *times <= TIMES && kinds < KINDS {
            drop(heard);
            // (It also has something to say while a thread goes, which can write no log any more.)
            let _ = std::panic::catch_unwind(|| tracing::warn!("PC renderer: Direct3D's debug layer ({}): {text}", id.0));
        }
    }
    if std::env::var_os("LARP_D3D12_DEBUG").is_some()
        && let Ok(messages) = device.cast::<ID3D12InfoQueue1>()
    {
        let mut kept = 0;
        // SAFETY: a function that is always there.
        let heard = unsafe { messages.RegisterMessageCallback(Some(said), D3D12_MESSAGE_CALLBACK_FLAG_NONE, std::ptr::null_mut(), &mut kept) };
        tracing::info!("PC renderer: Direct3D's debug layer watches{}", if heard.is_ok() { "; what it says stands here" } else { "" });
    }
}

/// `D3D12_ERROR_INVALID_REDIST`: the runtime that the program names is not where it says.
const NO_RUNTIME: i32 = 0x887E_0003_u32 as i32;

fn device_of(card: &IDXGIAdapter1) -> Result<ID3D12Device, String> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a plain creation.
    unsafe { D3D12CreateDevice(card, D3D_FEATURE_LEVEL_12_0, &mut device) }.map_err(|e| {
        let why = err("no Direct3D 12 device")(e.clone());
        // (The program names the runtime it wants: `system::program`.)
        if e.code().0 == NO_RUNTIME { format!("{why} (the folder D3D12 with Microsoft's D3D12Core.dll belongs beside the program)") } else { why }
    })?;
    device.ok_or_else(|| "no Direct3D 12 device".into())
}

/// Makes the device of the first card that can do all it takes. An error says what each card lacks. Call once.
pub(super) fn make() -> Result<(), String> {
    watched();
    let mut refused = Vec::new();
    for (card, said) in cards()? {
        let name = String::from_utf16_lossy(&said.Description).trim_end_matches('\0').to_owned();
        if said.VendorId == driver_profile::NVIDIA {
            driver_profile::ask_for_room();
        }
        if said.VendorId == driver_profile::NVIDIA && super::only_compiles().is_none() {
            super::streamline::init(said.AdapterLuid);
        }
        let device = match device_of(&card) {
            Ok(device) => device,
            Err(why) => {
                refused.push(format!("{name}: {why}"));
                continue;
            }
        };
        let can = Can::of(&device);
        let lacks = can.lacks();
        if !lacks.is_empty() {
            refused.push(format!("{name} does not have {}", lacks.join(", ")));
            continue;
        }
        hear(&device);
        if said.VendorId == 0x1002 {
            super::drivers_own::stays();
        }
        // (What the game's heaps are made of is opened from here on, before the game has it.)
        crate::system::pieces::open_with(&device)?;
        // (Before anything else is made with the device.)
        let samplers = sampler_places::take(&device)?;
        // SAFETY: plain creations and queries.
        let (graphics, driver) = unsafe {
            // (Frame generation wants the queue made its way.)
            let graphics: ID3D12CommandQueue = match super::streamline::device_made(&device) {
                Some(queue) => queue,
                None => device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .map_err(err("the queue for graphics"))?,
            };
            (graphics, card.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64)
        };
        let version: Vec<_> = (0..4).rev().map(|i| (driver >> (16 * i) & 0xffff).to_string()).collect();
        tracing::info!(
            "PC renderer: the card: {name}, {} MiB, driver {}; {can:x?}; memory written in place comes from: {:?}",
            said.DedicatedVideoMemory >> 20,
            version.join("."),
            in_place(&device)
        );
        let blackwell = said.VendorId == driver_profile::NVIDIA && super::mfg::classify_adapter_description(&name) == super::mfg::Arch::Blackwell;
        if blackwell {
            tracing::info!("PC renderer: RTX 50 (Blackwell) detected: skipping broken-glass crash pass (LARP_RTX50_GLASS_FIX=0 to re-enable)");
        }
        let _ = CARD.set(Card {
            device,
            graphics,
            name,
            memory: said.DedicatedVideoMemory as u64,
            vendor: said.VendorId,
            driver,
            blackwell,
            _samplers: samplers,
        });
        if should_reserve_vram(said.DedicatedVideoMemory as u64, is_uma(), std::env::var("LARP_PC_VRAM_RESERVE").ok().as_deref()) {
            reserve_local_vram(&card);
        }
        return Ok(());
    }
    Err(if refused.is_empty() { "this PC has no graphics card".into() } else { refused.join("; ") })
}

/// Maximum dedicated VRAM (`<= 12.5 GiB` covers 4/6/8/10/12 GB discrete GPUs) that hints WDDM to protect working set.
const RESERVE_VRAM_MAX: u64 = 12_800 << 20;

fn should_reserve_vram(dedicated: u64, uma: bool, raw_env: Option<&str>) -> bool {
    if raw_env.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        return false;
    }
    !uma && dedicated > 0 && dedicated <= RESERVE_VRAM_MAX
}

/// Hints WDDM to protect the game's working set on `<= 12 GB` discrete GPUs via `SetVideoMemoryReservation` (`LARP_PC_VRAM_RESERVE=0` disables).
fn reserve_local_vram(card: &IDXGIAdapter1) {
    let Ok(adapter3) = card.cast::<IDXGIAdapter3>() else { return };
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: plain query into initialized struct.
    if unsafe { adapter3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.is_err() {
        return;
    }
    let want = info.Budget.saturating_sub(256 << 20).min(info.AvailableForReservation);
    if want == 0 {
        return;
    }
    // SAFETY: live IDXGIAdapter3; failure is non-fatal.
    if unsafe { adapter3.SetVideoMemoryReservation(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, want) }.is_ok() {
        tracing::info!(
            "PC renderer: reserved {} MiB local VRAM with WDDM (budget {} MiB, avail {} MiB)",
            want >> 20,
            info.Budget >> 20,
            info.AvailableForReservation >> 20,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_is_not_enough_is_told_all_it_lacks() {
        assert_eq!(Can::default().lacks().len(), 7);
        let enough = Can { model: 0x66, binding: 3, tiles: 2, mesh: 10, rays: 11, barriers: true, in_place: true };
        assert_eq!(enough.lacks(), Vec::<&str>::new());
        assert_eq!(Can { rays: 10, in_place: false, ..enough }.lacks().iter().map(|l| &l[..6]).collect::<Vec<_>>(), ["ray tr", "memory"]);
    }

    #[test]
    fn what_is_said_of_many_objects_is_one_kind() {
        let said = |object, slot| kind(&format!("ID3D12Device::CreateView: Resource (0x{object:016X}:'window {object:#x}') in slot {slot} is no 2D texture"));
        assert_eq!(said(0x255_B8B8_5D10_u64, 7), said(0x9, 341_573));
        assert_ne!(said(9, 7), kind("ID3D12Device::CreateView: Resource (0x9:'window 0x9') in slot 7 is no 3D texture"));
    }

    #[test]
    fn unified_memory_cards_are_detected_with_or_without_a_bios_carveout() {
        assert!(!shares_memory(false, Some([[2 << 30, 7 << 30], [1 << 30, 15 << 30]])));
        assert!(!shares_memory(false, None));
        assert!(shares_memory(true, None));
        assert!(shares_memory(true, Some([[1 << 30, 2 << 30], [0, 14 << 30]])));
        // A 2 GiB BIOS UMA carveout where DXGI places all unified memory in LOCAL (`non_local_room == 0`).
        assert!(shares_memory(false, Some([[5 << 30, 8 << 30], [0, 0]])));
    }

    #[test]
    fn vram_reservation_covers_4_to_12gb_discrete_cards_and_honors_kill_switch() {
        for mib in [4_096u64, 6_144, 8_192, 10_240, 12_288] {
            assert!(should_reserve_vram(mib << 20, false, None), "{mib} MiB discrete should reserve");
        }
        assert!(!should_reserve_vram(16_384 << 20, false, None), "16 GB discrete leaves reservation untouched");
        assert!(!should_reserve_vram(8_192 << 20, true, None), "UMA/iGPU must not reserve system RAM");
        assert!(!should_reserve_vram(0, false, None));
        assert!(!should_reserve_vram(6_144 << 20, false, Some("0")));
        assert!(!should_reserve_vram(8_192 << 20, false, Some("off")));
    }

    #[test]
    fn the_card_the_tests_draw_with_is_enough() {
        if crate::render::testgpu::Gpu::get().is_none() {
            return;
        }
        let all = cards().unwrap();
        let enough = all.iter().any(|(card, _)| device_of(card).is_ok_and(|device| Can::of(&device).lacks().is_empty()));
        assert!(enough, "{:?}", all.iter().map(|(card, _)| device_of(card).map(|d| Can::of(&d))).collect::<Vec<_>>());
    }
}
