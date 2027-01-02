// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What is changed in the engine itself, apart from the functions that reached for the console (those are [`crate::render`]'s, [`crate::system`]'s
//! and the sound's): mistakes of its own that a PC brings out, sizes it has for one screen only, and what the player's settings ask of it.
//!
//! All of it is of one build of the game. Every change compares the bytes it replaces first; one that does not fit stops the start, for then the
//! program is not the one these tables are of.
use std::sync::atomic::AtomicUsize;

use larp_game::hooks::{Function, Hooks};

mod addon_records;
mod batch_list_fill;
mod batches;
pub mod budget;
pub mod color_filter;
pub mod crowds;
pub mod effects;
mod entity_components;
mod event_pool;
pub mod first_person;
mod gone_child;
mod hair;
mod image;
mod interior_bounds;
mod beside;
pub(crate) mod camera;
pub(crate) mod job_room;
pub(crate) mod jobs;
mod kind_lookup;
mod lamp_maps;
mod latency;
mod light_cache;
mod loading_frame;
mod model_check;
pub(crate) mod object_room;
pub(crate) mod order;
mod page_transitions;
mod patch_pair;
pub(crate) mod pool;
mod pool_full;
pub(crate) mod pressure;
pub mod rain;
mod rain_range;
mod ranges;
pub(crate) mod reflections;
mod rope_step;
pub(crate) mod rt_tune;
pub(crate) mod sceneguard;
pub(crate) mod screenfx;
mod script_rate;
mod secondary_cull;
mod shared_pages;
mod small;
pub mod sun_shadow;
mod tables;
mod textures;
pub mod threads;
mod title_code;
mod underwater_glass;
mod unheld;
pub(crate) mod upscaler;
mod vehicle_lod_distances;
pub mod view_angle;
mod view_edges;
mod visible;
mod water_clock;
pub(crate) mod water_order;
mod weather;
mod wide_clear;

pub use small::leave_out_levels;

fn enabled(name: &str) -> bool {
    !matches!(
        std::env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Where the engine has its functions and data.
pub fn places() -> Result<&'static Hooks, String> {
    larp_game::hooks::hooks(crate::title::BUILD).ok_or_else(|| "the engine: no table for this build of the game".into())
}

/// What a table must have for this build.
fn known<T>(entry: Option<T>, what: &str) -> Result<T, String> {
    entry.ok_or_else(|| format!("the engine: {what} is not in the table for this build"))
}

/// Puts `ours` before a function of the engine's, which can be called through `original` from then on.
///
/// # Safety
/// `f` is of the program mapped at `base`, of which nothing runs yet, and `ours` has the function's signature.
unsafe fn before(base: usize, f: &Function, ours: usize, original: &AtomicUsize, what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) }.map_err(|e| format!("the engine: {what} at +{:#x}: {e}", f.rva))
}

/// Changes some bytes of the engine's code.
///
/// # Safety
/// `rva` is in the program mapped at `base`, and nobody runs that code now.
unsafe fn change(base: usize, rva: usize, old: &[u8], new: &[u8], what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { larp_loader::patch(base + rva, old, new) }.map_err(|e| format!("the engine: {what} at +{rva:#x}: {e}"))
}

/// The calling thread's block of the program's thread-local data (nought: it has none).
pub(crate) fn thread_block() -> usize {
    let array: usize;
    // SAFETY: the thread's own pointer to its array of blocks.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    match larp_loader::title_tls_index() {
        // SAFETY: the array has a place for every module with such data.
        Some(slot) if array != 0 => unsafe { ((array + slot as usize * 8) as *const usize).read() },
        _ => 0,
    }
}

/// The calling thread's second context, for lists that run beside the drawing (nought: it has none, or none now; [`beside`]).
pub(crate) fn second_context() -> usize {
    match (places().ok().and_then(|p| p.subrender), thread_block()) {
        (None, _) | (_, 0) => 0,
        // SAFETY: the engine's word in the thread's own block.
        (Some(s), block) => unsafe { ((block + s.beside.second) as *const usize).read() },
    }
}

/// Puts all of them in place.
///
/// # Safety
/// The program of this build ([`crate::title::BUILD`]) is mapped at `base` and nothing of it runs yet; the settings are loaded.
pub unsafe fn install(base: usize) -> Result<(), String> {
    let hooks = places()?;
    // SAFETY: by contract.
    unsafe {
        visible::install(crate::title::BUILD, base)?;
        shared_pages::install(crate::title::BUILD, base);
        ranges::install(base, hooks)?;
        tables::install(base, hooks)?;
        textures::install(base)?;
        small::install(base, hooks)?;
        upscaler::install(base, hooks)?;
        camera::install(base, hooks)?;
        jobs::install(base)?;
        loading_frame::install(base, hooks)?;
        batches::install(base)?;
        object_room::install(base)?;
        job_room::install(base)?;
        order::install(base, hooks)?;
        pool::install(base);
        effects::install(base)?;
        screenfx::install(crate::title::BUILD, base);
        sun_shadow::install(base)?;
        hair::install(base);
        first_person::install(base, hooks)?;
        view_angle::install(base)?;
        crowds::install(base, hooks)?;
        color_filter::install(crate::title::BUILD, base);
        rain_range::install(base, hooks)?;
        latency::install(base, hooks)?;
        water_order::install(base)?;
        water_clock::install(base);
        unheld::install(base, hooks);
        secondary_cull::install(base, hooks);
        rt_tune::install(base);
        // (With Ray Reconstruction on: full-res reflections + tile separation;
        //  with Ray Reconstruction off: tile separation only so switching down from Ultra GI never corrupts tiles.)
        if crate::render::rr::on() {
            if let Err(why) = reflections::install(base) {
                tracing::warn!("{why}");
            }
        } else if let Err(why) = reflections::install_tiles_only(base) {
            tracing::warn!("{why}");
        }
    }
    // Suspect/PengVIn/Kelvaroq/Clancy/Coroq engine crash & stability guards (`LARP_PC_GAME_GUARDS=0` / `LARP_SCRIPT_RATE=0` opt-out).
    event_pool::install(base);
    vehicle_lod_distances::install(base);
    interior_bounds::install(base);
    entity_components::install(base);
    page_transitions::install(base);
    model_check::install(base);
    kind_lookup::install(base);
    addon_records::install(base);
    gone_child::install(base);
    pool_full::install(base);
    script_rate::install(base);
    // EngineHook Stage-1 safe runtime optimizations (`LARP_BATCH_LIST_FILL=0`, `LARP_WIDE_CLEAR=0` opt-out).
    batch_list_fill::install(base);
    wide_clear::install(base);
    // EngineHook Stage-6C safe visual & physics fixes (`LARP_LAMP_MAPS=0`, `LARP_VIEW_EDGES=0`,
    // `LARP_UNDERWATER_GLASS=0`, `LARP_ROPE_STEP=0`, `LARP_LIGHT_CACHE=0` opt-out).
    lamp_maps::install(base);
    view_edges::install(base);
    underwater_glass::install(base);
    rope_step::install(base);
    light_cache::install(base);
    // (These two only if they are asked for: `LARP_WEATHER_FIX=1`, `LARP_RAIN_FIX=1` or the setting.)
    weather::install(base);
    rain::install(base, weather::installed());
    tracing::info!("the engine: every change is in place");
    Ok(())
}
