// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! NVIDIA's low latency mode, "Reflex", and our own frame-start pacing ([`lead`]).
//!
//! The driver holds the engine's update at the beginning of a frame until the card can take what it makes, so that the player's input is
//! read as late as it can be. It has to hear where each frame's simulation, submission and present begin and end, under one number; frame
//! generation needs the same. (The way of larp-dilih 1.2.2: GPL-3.0, plus Darner's direct NVAPI & [`lead`] pacing.)
//!
//! When Streamline frame generation is not actively running, [`lead::waits`] replaces the driver's sleep by default so the engine's 10 ms
//! command-list trickle does not leave the GPU idle between frames (`LARP_PC_LEAD=0` restores driver sleep; `LARP_PC_LEAD=1` forces [`lead`]).
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::core::Interface;

use super::driver_profile::{Driver, NVIDIA};
use super::{framegen, lead, streamline};

/// Streamline's / NVAPI's numbers for what a marker says (`NV_LATENCY_MARKER_TYPE`).
const SIMULATION: [u32; 2] = [0, 1];
const SUBMISSION: [u32; 2] = [2, 3];
const PRESENT: [u32; 2] = [4, 5];
/// More frames than these are never on their way: what is older did not come to its present.
const POSTED: usize = 4;

const SET_SLEEP_MODE: u32 = 0xac1c_a9e0;
const SLEEP: u32 = 0x852c_d1d2;
const SET_LATENCY_MARKER: u32 = 0xd998_4c05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    least_us: u32,
    markers: u8,
    least_queue_time: u8,
    rest: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    rest: [u64; 8],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

struct Api {
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
}

#[derive(Clone, Copy)]
enum Way {
    Driver(&'static Api),
    Streamline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeadMode {
    Off,
    Auto,
    Force,
}

fn lead_mode() -> LeadMode {
    static MODE: OnceLock<LeadMode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_PC_LEAD").ok().as_deref().map(str::trim) {
        Some("0" | "off" | "false") => LeadMode::Off,
        Some("1" | "on" | "true") => LeadMode::Force,
        _ => LeadMode::Auto,
    })
}

const OURS: u8 = 4;
const NOTHING: u8 = u8::MAX;

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static BY_STREAMLINE: AtomicBool = AtomicBool::new(false);
static GIVEN: AtomicU8 = AtomicU8::new(NOTHING);
static ACTIVE: AtomicBool = AtomicBool::new(false);

static LAST: AtomicU64 = AtomicU64::new(0);
static TICK: AtomicU64 = AtomicU64::new(0);
static FLIPPED: AtomicU64 = AtomicU64::new(0);
static BUILT: AtomicU64 = AtomicU64::new(0);

/// Frames, and whether a tick gave their number.
#[derive(Default)]
struct Row {
    posted: VecDeque<(u64, bool)>,
    current: Option<(u64, bool)>,
}
static ROW: Mutex<Option<Row>> = Mutex::new(None);

/// Sleeps, microseconds slept; presents under a tick's number and under one of their own; refused.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn row() -> MutexGuard<'static, Option<Row>> {
    let mut row = ROW.lock().unwrap_or_else(PoisonError::into_inner);
    row.get_or_insert_with(Row::default);
    row
}

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

/// Whether ticks wait by our own reckoning ([`lead`]).
pub(super) fn ours() -> bool {
    ACTIVE.load(Relaxed) && GIVEN.load(Relaxed) & OURS != 0
}

fn load_nvapi() -> Result<Api, String> {
    let device = &super::card::get().ok_or("there is no device")?.device;
    // SAFETY: plain queries about the card the device is of.
    let vendor = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(|e| format!("which card it is: {e}"))?;
        let card: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).map_err(|e| format!("which card it is: {e}"))?;
        card.GetDesc1().map_err(|e| format!("which card it is: {e}"))?.VendorId
    };
    if vendor != NVIDIA {
        return Err("the card is not NVIDIA's".into());
    }
    let driver = Driver::load().map_err(|why| why.0)?;
    // SAFETY: the driver's functions of these numbers, with their signatures from `nvapi.h`.
    unsafe {
        Ok(Api {
            device: device.as_raw() as usize,
            set_sleep_mode: driver.get(SET_SLEEP_MODE).map_err(|why| why.0)?,
            sleep: driver.get(SLEEP).map_err(|why| why.0)?,
            marker: driver.get(SET_LATENCY_MARKER).map_err(|why| why.0)?,
        })
    }
}

/// `LARP_REFLEX_WITH_XEFG=1` overrides the automatic pause of NVAPI Reflex while Intel XeSS Frame Generation
/// (which runs its own XeLL pacer and multiplies DXGI presents) is active.
fn reflex_with_xefg() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_REFLEX_WITH_XEFG").is_some_and(|v| v == "1"))
}

/// Computes the effective `(tag, through_streamline)` Reflex mode:
/// pauses raw NVAPI Reflex while Intel XeSS FG runs XeLL so the two sleepers/marker streams never fight
/// over mismatched DXGI present counts (matching Track 1 commit `03a2481b`).
fn effective_wanted(mode: u8, through: bool, fg: bool, xefg_on: bool, allow_with_xefg: bool, lead: LeadMode) -> (u8, bool) {
    if xefg_on && !allow_with_xefg {
        return (0, false);
    }
    let use_lead = match lead {
        LeadMode::Off => false,
        LeadMode::Force => mode != 0,
        LeadMode::Auto => mode != 0 && (!through || !fg),
    };
    let tag = mode | if use_lead { OURS } else { 0 };
    (tag, through)
}

fn wanted_mode() -> (u8, bool) {
    let xefg_on = super::xefg::on();
    let allow_with_xefg = xefg_on && reflex_with_xefg();
    if xefg_on && !allow_with_xefg {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                "Reflex: paused while XeSS frame generation uses Intel XeLL (set LARP_REFLEX_WITH_XEFG=1 to force both)"
            );
        }
    }
    let through = streamline::reflex_ready();
    let mode = if through { streamline::low_latency() as u8 } else { 1 };
    effective_wanted(mode, through, framegen::on(), xefg_on, allow_with_xefg, lead_mode())
}

#[cold]
fn give(wanted: u8, through: bool) {
    static TELLS: Mutex<()> = Mutex::new(());
    let _one = TELLS.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted && BY_STREAMLINE.load(Relaxed) == through {
        return;
    }
    let mode = wanted & !OURS;
    let use_lead = wanted & OURS != 0;
    let on = mode != 0;
    let active = if through {
        let send = if use_lead { 0 } else { u32::from(mode) };
        let said = streamline::reflex_mode(send);
        tracing::info!(
            "Reflex: {} (Streamline says {said}{})",
            ["off, only its markers are given", "on", "on with boost"][mode.min(2) as usize],
            if use_lead { ", pacing via lead" } else { "" }
        );
        on && said == 0
    } else if on {
        match API.get_or_init(load_nvapi) {
            Ok(api) => {
                let mut sm = SleepMode {
                    version: version::<SleepMode>(),
                    low_latency: u8::from(!use_lead),
                    boost: u8::from(mode >= 2),
                    least_us: 0,
                    markers: 1,
                    least_queue_time: 0,
                    rest: [0; 30],
                };
                // SAFETY: the renderer's device and a valid V1 SleepMode struct.
                let answer = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut sm) };
                if answer != 0 {
                    tracing::warn!("Reflex: driver refused low latency mode ({answer})");
                } else {
                    tracing::info!(
                        "Reflex: direct NVAPI {}{}",
                        if mode >= 2 { "on with boost" } else { "on" },
                        if use_lead { ", pacing via lead" } else { "" }
                    );
                }
                answer == 0
            }
            Err(why) => {
                tracing::info!("Reflex: not available ({why})");
                false
            }
        }
    } else {
        if let Some(Ok(api)) = API.get() {
            let mut sm = SleepMode {
                version: version::<SleepMode>(),
                low_latency: 0,
                boost: 0,
                least_us: 0,
                markers: 0,
                least_queue_time: 0,
                rest: [0; 30],
            };
            // SAFETY: live device and valid V1 SleepMode struct to disable Reflex cleanly.
            let _ = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut sm) };
        }
        false
    };
    BY_STREAMLINE.store(through, Relaxed);
    lead::anew();
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Release);
}

fn api() -> Option<Way> {
    let (wanted, through) = wanted_mode();
    if GIVEN.load(Acquire) != wanted || BY_STREAMLINE.load(Relaxed) != through {
        give(wanted, through);
    }
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    if BY_STREAMLINE.load(Relaxed) {
        Some(Way::Streamline)
    } else {
        Some(Way::Driver(API.get()?.as_ref().ok()?))
    }
}

fn mark(way: Way, kind: u32, frame: u64) {
    let answer = match way {
        Way::Streamline => streamline::reflex_marker(kind, frame),
        Way::Driver(api) => {
            let mut m = Marker { version: version::<Marker>(), frame, kind, rest: [0; 8] };
            // SAFETY: the renderer's device and a valid V1 Marker struct.
            unsafe { (api.marker)(api.device as *mut c_void, &mut m) }
        }
    };
    COUNTS[4].fetch_add((answer != 0).into(), Relaxed);
}

/// The engine's functions as they were.
pub(crate) static TICKS: AtomicUsize = AtomicUsize::new(0);

/// In place of the engine's tick, on its update thread.
pub(crate) extern "system" fn tick(state: usize) -> usize {
    // SAFETY: the function whose place this took.
    let engine: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TICKS.load(Acquire)) };
    let Some(way) = api() else {
        // While NVAPI Reflex is paused for Intel XeSS FG, bound CPU-to-GPU lead via the V_K fence cap
        // (matching Track 1 `larp-src/reflex.rs` + `dlssfg::wait_previous_frame()`).
        super::xefg::wait_previous_frame();
        return engine(state);
    };
    let frame = number();
    let began = Instant::now();
    let answer = if ours() {
        lead::waits(frame);
        0
    } else {
        match way {
            Way::Streamline => streamline::reflex_sleep(frame),
            // SAFETY: the renderer's device.
            Way::Driver(api) => unsafe { (api.sleep)(api.device as *mut c_void) },
        }
    };
    COUNTS[4].fetch_add((answer != 0).into(), Relaxed);
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    if super::xefg::on() {
        super::xefg::wait_previous_frame();
    }
    TICK.store(frame, Relaxed);
    lead::begins(frame);
    mark(way, SIMULATION[0], frame);
    let result = engine(state);
    TICK.store(0, Relaxed);
    mark(way, SIMULATION[1], frame);
    result
}

/// The frame heaps turn: the tick has a frame for the render thread.
pub(super) fn built() {
    let frame = TICK.load(Relaxed);
    if frame != 0 && FLIPPED.swap(frame, Relaxed) != frame {
        lead::built(frame);
        BUILT.store(frame, Relaxed);
    }
}

/// The engine's render thread begins a frame. (One that has its token already is shown again.)
pub(crate) fn posted(token: u64) {
    let built = BUILT.swap(0, Relaxed);
    if token == 0 && (ACTIVE.load(Relaxed) || streamline::reflex_ready()) {
        lead::drawn(built);
        let frame = if built != 0 { (built, true) } else { (number(), false) };
        if let Some(row) = row().as_mut() {
            row.posted.push_back(frame);
            while row.posted.len() > POSTED {
                row.posted.pop_front();
            }
        }
    }
}

/// The thread that feeds the queues begins a frame.
pub(super) fn submits() {
    let Some(way) = api() else { return };
    let frame = {
        let mut row = row();
        let Some(row) = row.as_mut() else { return };
        let frame = row.posted.pop_front().unwrap_or_else(|| (number(), false));
        row.current = Some(frame);
        frame.0
    };
    mark(way, SUBMISSION[0], frame);
}

/// It is about to present one: its number (0: nobody wants to know).
pub(super) fn present() -> u64 {
    let Some(way) = api() else { return 0 };
    let (frame, ticked) = row().as_mut().and_then(|row| row.current.take()).unwrap_or_else(|| (number(), false));
    COUNTS[if ticked { 2 } else { 3 }].fetch_add(1, Relaxed);
    mark(way, SUBMISSION[1], frame);
    mark(way, PRESENT[0], frame);
    frame
}

pub(super) fn presented(frame: u64) {
    if frame != 0
        && let Some(way) = api()
    {
        mark(way, PRESENT[1], frame);
    }
}

/// What the log says of it now and then.
pub(super) fn line() -> Option<String> {
    (ACTIVE.load(Relaxed) || streamline::reflex_ready()).then(|| {
        let [sleeps, slept, ticked, own, refused] = COUNTS.each_ref().map(|c| c.load(Relaxed));
        format!(
            "Reflex: {sleeps} sleeps of {:.2} ms on average; {ticked} presents under their tick's number, {own} under one of their own; {refused} calls refused",
            slept as f64 / 1000.0 / sleeps.max(1) as f64
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_nvapi_reflex_while_xefg_is_active_unless_overridden() {
        // Default under XeSS FG: NVAPI Reflex completely paused (no half-markers fighting XeLL).
        assert_eq!(effective_wanted(1, false, true, true, false, LeadMode::Auto), (0, false));
        assert_eq!(effective_wanted(2, false, true, true, false, LeadMode::Force), (0, false));
        // Opt-in override (`LARP_REFLEX_WITH_XEFG=1`): restores normal mode selection.
        assert_eq!(effective_wanted(1, false, true, true, true, LeadMode::Auto), (1 | OURS, false));
        // Native & Streamline unchanged when XeSS FG is off.
        assert_eq!(effective_wanted(1, false, false, false, false, LeadMode::Auto), (1 | OURS, false));
        assert_eq!(effective_wanted(1, true, true, false, false, LeadMode::Auto), (1, true));
    }
}
