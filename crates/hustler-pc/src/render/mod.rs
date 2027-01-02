// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The renderer: what draws the game's frame (`docs/PC_RENDER.md`).
//!
//! The engine's own graphics functions are replaced as a whole: what they would have written as console commands is read from the
//! engine's state and recorded into D3D12 command lists of ours. No console command, table or descriptor is made or read on the way.
//!
//! * [`desc`]: a pipeline as the engine describes it (programs by hash, fixed-function state).
//! * [`plan`]: what a pipeline of ours wants set before a draw or dispatch, in root parameter order.
//! * [`pack`]: the finished PC programs and their binding data ([`bindings`]). [`rootsig`]: a pipeline's root signature and its plan, made
//!   of that data. [`pipelines`]: all of it for a description, and the pipeline state from a thread of its own ([`values`] and [`joined`]: which
//!   programs fit each other; [`formats`]: the engine's formats as the card has them). [`programs`]: the engine's pipeline objects.
//! * [`card`]: which card, and its device. [`space`]: the title's memory on the card, [`buffers`]: what the engine puts into it. [`textures`], [`targets`], [`views`]: what is
//!   drawn into and read from. [`files`]: the textures of the game's files. [`rays`]: the structures rays are traced through.
//! * [`device`]: what the engine takes for the console's device; [`objects`], [`resources`], [`samplers`]: what that gives it; [`sizes`], [`pace`],
//!   [`met`]: what it answers and hears.
//! * [`engine`]: what is read of the engine's state. [`recorder`]: draws, dispatches, clears, copies and queries, made of it; [`layouts`]: the
//!   barriers between them. [`submit`]: the lists on the card's queues. [`present`]: the end of a frame. [`screen`]: the window.
//! * [`hooks`]: the engine's functions that all this takes the place of, [`on256`]: numbers changed in others; [`start`]: how it gets there. [`sheet`]: what is in our textures,
//!   [`listing`]: what was drawn, [`crash`]: what the card was at when it stopped, [`driver`]: what the driver does about pipelines.
mod ahead;
pub mod bindings;
pub(crate) mod between;
pub(crate) mod bright;
mod buffers;
mod cached;
pub(crate) mod card;
pub(crate) mod capture;
mod collect;
pub(crate) mod clock;
pub(crate) mod compiled;
mod costs;
mod crash;
mod driver;
mod driver_profile;
mod drivers_own;
pub(crate) mod created;
pub mod desc;
mod device;
pub mod formats;
pub mod joined;
pub mod pack;
pub mod pipelines;
pub mod plan;
pub(crate) mod pool;
pub(crate) mod poolheap;
pub mod rootsig;
pub(crate) mod rr;
pub mod values;
pub(crate) mod decode;
mod ends;
pub(crate) mod engine;
mod fast;
mod fidelity;
mod field;
mod finished;
mod given_back;
mod governor;
pub(crate) mod grade;
pub(crate) mod files;
mod files_card;
mod files_heat;
mod files_tiles;
pub mod frames;
pub(crate) mod handles;
mod hooks;
pub(crate) mod kept;
pub(crate) mod labels;
mod layouts;
mod let_off;
mod lead;
pub(crate) mod libraries;
mod limit;
pub(crate) mod mapper;
mod menucap;
mod meshtrim;
mod met;
mod no_drop_once;
mod nvapi;
mod nvapi_rt;
mod objects;
mod on256;
pub mod output;
mod pace;
mod parts;
pub mod pictures;
mod present;
pub(crate) mod ffx;
pub(crate) mod framegen;
pub(crate) mod fsrfg;
pub(crate) mod mfg;
pub(crate) mod mvfg;
pub(crate) mod reflex;
pub(crate) mod streamline;
pub(crate) mod xefg;
#[allow(dead_code)]
mod streamline_abi;
mod listing;
mod looks;
mod screen;
pub(crate) mod shared;
mod sheet;
pub(crate) mod shelf;
pub(crate) mod places;
mod prepare;
pub(crate) mod programs;
mod promoted_rows_opt;
mod promise;
pub(crate) mod rays;
pub(crate) mod read_back;
pub(crate) mod recorder;
mod rectangles;
pub(crate) mod records;
mod residency;
pub(crate) mod resources;
mod rings;
mod sampler_places;
mod samplers;
mod sizes;
pub(crate) mod slow;
pub(crate) mod space;
mod stale;
mod start;
mod stock;
mod strayed;
pub(crate) mod submit;
pub(crate) mod targets;
pub(crate) mod textures;
mod tokens;
mod trial;
mod turns;
pub(crate) mod ui_half;
mod unchanged;
pub(crate) mod views;
mod way;
mod water;
#[cfg(test)]
pub(crate) mod testgpu;
#[cfg(test)]
mod barriers_cost;

pub(crate) use files::Landing;
pub use collect::{Then, before_all, only_collects};
pub(crate) use hooks::through;
pub(crate) use hooks::upscale::{Named, upscale};
pub(crate) use recorder::Renderer;
pub use prepare::{compile_everything, only_compiles};
pub use start::{Places, install};

/// Makes the device this renderer draws with. An error says what the PC's cards lack. Call once, before anything else asks for a device.
pub fn card() -> Result<(), String> {
    card::make().map_err(|e| format!("PC renderer: {e}"))
}

/// Wants pictures of everything this renderer draws into, at the end of the next frame: files whose names begin with `path`.
pub fn contact_sheet(path: &std::path::Path) {
    sheet::ask(path);
}

/// Live `F6` diagnostic capture (`LARP_CAPTURE=<folder>`): contact sheet + consecutive PNGs + XeSS FG trace.
pub(crate) fn capture_diag() {
    capture::trigger();
}

/// How many of the engine's pipelines are asked for and not made yet.
pub fn pipelines_waiting() -> u64 {
    hooks::pipelines_waiting()
}

/// How many bytes of the card's memory are in pictures that the engine gave up and that are not gone yet.
pub(crate) fn pictures_given_up() -> u64 {
    hooks::pictures_given_up()
}

/// The card's device, once there is one.
pub(crate) fn device() -> Option<&'static windows::Win32::Graphics::Direct3D12::ID3D12Device> {
    card::get().map(|card| &card.device)
}

/// Whether the light each point of the picture gives back is its own from here on (`engine/reflections.rs`), for the programs that ask.
pub(crate) fn reflections(each_its_own: bool) {
    fidelity::words::reflections(each_its_own);
}

/// How many bytes of memory the card has (0: there is no card yet).
pub(crate) fn card_memory() -> u64 {
    card::get().map_or(0, |card| card.memory)
}

/// Active adapter description and dedicated VRAM bytes (for F9 hardware specs).
pub(crate) fn card_description_and_memory() -> Option<(String, u64)> {
    card::get().map(|c| (c.name.clone(), c.memory))
}

/// Active adapter PCI vendor ID (`0x10DE` NVIDIA, `0x1002` AMD, `0x8086` Intel; `0` before init).
pub(crate) fn card_vendor() -> u32 {
    card::get().map_or(0, |c| c.vendor)
}

/// What the game has of the card's memory, and what Windows gives it.
pub(crate) fn card_memory_used() -> Option<[u64; 2]> {
    card::memory_used()
}

/// How busy the card is, in percent, if its driver says so.
pub(crate) fn card_busy() -> Option<f32> {
    driver_profile::busy()
}

/// Where so many bytes of the game's files go that somebody wants at this address.
pub(crate) fn landing(at: usize, bytes: usize) -> Landing {
    handles::files().map_or(Landing::There, |files| files.landing(at, bytes))
}

/// They are there, or (`ok`) will not come.
pub(crate) fn landed(landing: Landing, bytes: usize, ok: bool) {
    if let (Landing::Texture(buffer, from), Some(files)) = (landing, handles::files()) {
        files.bytes_landed(&buffer, from, bytes, ok);
    }
}

/// Streamed memory goes back to its pool, and others get it: nothing of it may be seen any more.
pub(crate) fn memory_goes(address: usize, bytes: usize) {
    hooks::streamed_out(address, bytes);
}

/// For a game that stands still: how far the card's queues are, and what they wait for.
pub(crate) fn standing() -> Option<String> {
    hooks::standing()
}
