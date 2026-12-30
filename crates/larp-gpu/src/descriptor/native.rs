//! `LARP_NATIVE_DESC=1` (12-20, milestone N4 steps 1 and 2, off by default):
//! views the title creates become real D3D12 descriptors at once.
//!
//! Step 2 adds, to the texture views of step 1: samplers and console samplers
//! (a real `CreateSampler` into the matching host sampler heap slot, the
//! description converted as the old path converts it); constant buffer views
//! and buffer shader and unordered views (raw, typed, structured, with a
//! counter) whose whole range lies in a native extent of `crate::nativemem`,
//! made on the extent's imported buffer at the extent's host address (a range
//! outside the extents is counted as such and left to the old path); a null
//! descriptor in every slot of a host heap when it is made, and again in a
//! slot that stops being native, so a slot the title never wrote reads null
//! as on the console; and the title's own table fill ([`filled`]).
//!
//! One real host descriptor heap stands behind each title descriptor heap, of
//! the same type and count and so the same index space: the title's record at
//! `start + i * step` has its real descriptor at index `i` of the host heap.
//! When the title creates a shader view, unordered view, render target view
//! or depth view of a texture that already has a host texture, the device's
//! own `Create*View` is called there and then, with no list and no later
//! rebuild in between. The slot is keyed by the generation of the record the
//! title wrote, so a later write of the record replaces it, and a record the
//! title changes some other way (a copy of bytes, a freed slot) no longer
//! matches the key and is seen to be stale ([`table`]).
//!
//! The title's record is still written as it always was: with the switch off
//! nothing here runs and nothing changes. Views this does not make are
//! counted by kind and reason ([`Why`]) and their slot is marked as not
//! native, so the old path stays the only owner of them.
//!
//! 12-20. Native draws use [`binding`] at SetDescriptorHeaps and [`table`]
//! to check the whole run of slots before setting a table base.
//!
//! 12-20 (N4 step 3, holes). A structured buffer view the host cannot take as
//! the title wrote it (its first byte is not a whole element of its stride)
//! is now native with `LARP_NATIVE_UNBOUND=1`: a raw view of its bytes that
//! begins on the 16 bytes at or below, and its alternate view the same, with
//! the bytes it begins early recorded for each slot in [`Shifts`], which the
//! native form reads and adds ([`NativeHeap::shift_slot`]). What the fills,
//! the copies and the tables in no heap of ours leave is counted by view
//! and reason ([`Spot`], [`Counts`], and the lines of [`line`]).
//!
//! 12-20 (N5 step 4b, twins, with `LARP_NATIVE_UNBOUND=1`). The alternate (raw)
//! views are no longer one for each of the first [`ALT_MAX`] title slots. A
//! slot that holds a buffer view takes the next free place of a compact region
//! of that many places ([`Twins`]), and gives it back when the slot stops
//! holding one. The shifts table (one dword for each slot the host heap holds)
//! says where: bits 4 and up the place, bits 0..3 the shift, 0 no twin (the
//! shader then reads the null slot). A buffer view that gets no place is
//! counted and marked ([`NO_TWIN`]); a draw whose program reads alternate
//! views is not bound natively over a table that holds one ([`twinless`]).
//!
//! 12-20 (N4 step 9, grid, `LARP_NATIVE_GRID=1`, needs `LARP_NATIVE_UNBOUND=1`).
//! Run nat125 left 5,988 draws a frame on a Hole for a structured view off its
//! element grid and 1,393 + 1,338 on a missing twin. The holes were views the
//! title writes into view heaps that no draw binds (they are made with no twin
//! place there, so off the grid meant no view) and copies carry such a hole to
//! the bound heap: those heaps now make the raw primary too, and the bound heap
//! makes the twin as it copies ([`NativeHeap::raw_primary_ok`]). The twin region
//! was not full (5,521 of 131,072 places used); the slots with no twin were views
//! whose last byte is not on a dword, or that run past their buffer, which
//! [`raw_from`] refused; it now covers the whole dwords, cut at the buffer's end,
//! and an empty view's twin is null. The 1,338 "no view record" were draws that
//! read a whole heap by a computed index, refused while any slot of the heap lacks
//! a twin: the count now names that slot's kind ([`Twins::first_lacking_slot`]).
//!
//! 12-20 (N4 step 4, `LARP_NATIVE_POOLTABLES=1`, needs `LARP_NATIVE_DESC=1`).
//! The title's table fill writes most of its tables into the transient pool,
//! which is no title descriptor heap. The title's biggest shader-visible view
//! heap now also owns the pool's slots: title slot `i` of the pool (the pool's
//! address by 32 bytes) is index `count + i` of that heap's index space
//! ([`NativeHeap::pool_window`]), and the fill makes real descriptors there at
//! fill time, as it does in the main heap.
//!
//! 12-20 (N4 step 5, the ring). Step 4 put those slots in the shader-visible
//! heap itself, which a ceiling of 1,000,000 held to 262,144 of them while
//! the title's fills wrote ~409,000 a frame (run nat120: 1,574 draws a frame
//! fell back for a table in no heap). The pool's descriptors are now made in
//! a CPU-only staging heap ([`Staged`], no ceiling) at the pool slot's index,
//! and a draw that binds a pool table copies its slots, with
//! `CopyDescriptorsSimple`, into a per-frame ring of the shader-visible heap
//! ([`ring`], [`NativeHeap::ring_copy`]); the table's base root constant is
//! the copy's place. A table is copied once a frame however many draws bind
//! it, and a place is used again only when every list that read it has
//! finished. The ring is [`ring_slots_wanted`] slots between the title's slots
//! and the null slot, instead of the 262,144 fixed ones.
//!
//! 12-20 (N5 step 7, ringtwins, with `LARP_NATIVE_POOLTABLES=1` and
//! `LARP_NATIVE_UNBOUND=1`). Run nat121 showed the twins of the pool's slots
//! were not made for the ring: a pool slot took a place of the main heap's
//! compact region for as long as it held a buffer view, the pool has millions
//! of slots, and the region (131,072) was full a few seconds in (485,110
//! buffer-view slots with no twin, 821 draws a frame refused for it). Now a
//! pool slot's twin is made in a second CPU-only staging heap, at the slot's
//! own index (no place is handed out), and its staged word says whether it has
//! one (bit 0, [`STAGED_TWIN`]) or should but has not (bit 1, [`STAGED_NONE`])
//! with the shift in bits 2..3. The ring copy of a table copies the twins of
//! its range too, with one more `CopyDescriptorsSimple`, into a twin region of
//! the visible heap that has one place for each ring slot (after the main
//! region), and writes each ring slot's dword in the per-slot table as for a
//! title slot: the shift and the field of that place ([`ring_word`]). The
//! native form needs nothing new: it reads the dword at the slot it
//! reads (a ring slot is a host slot like any), takes the field from it and
//! reads the twin at `span + field`. So a ring table is found by its one base
//! word (the ring copy's first slot), and its twins and records sit at that
//! base's slots in the same tables.
//!
//! 12-20. With LARP_NATIVE_CBV and LARP_NATIVE_UNBOUND, constants off
//! 256 bytes use a raw SRV in their own slot. Bit zero of the shift word
//! tells the native shader which load to issue. No twin is needed.
//!
//! 12-20 (N5 step 9, rawbuf, `LARP_NATIVE_RAWBUF=1`, needs `LARP_NATIVE_UNBOUND=1`).
//! Run nat126 showed the twin design at its ceiling: the main twin region was
//! full (131,072 of 131,072 places, 108,616 buffer-view slots with no twin), draws
//! fell back for a missing twin (~3,350 a frame) and for views off their element
//! grid (~6,750), and ~176,000 twins were copied into the ring each frame. The
//! common PC pattern replaces them: the primary descriptor of every structured
//! and raw buffer view is a raw view (R32 typeless, raw flag) that begins on the
//! 16 bytes at or below the view's first byte ([`raw_primary`]), and the bytes it
//! begins early are the slot's word in the per-slot table (bits 2..3, as ever),
//! with the stride in the slot's record ([`meta_word`]). The native form reads
//! `index * stride + remainder + byte` of the slot's own view. A typed view keeps
//! its typed descriptor; a constant view its constant one (or, off 256 bytes with
//! `LARP_NATIVE_CBV`, its raw one). There is no twin region (`alt` and the ring's
//! twin places are 0), no twin staging heap, no twin copy in the ring.
//! One word serves both switches: bits 2..3 the remainder of a raw buffer view or
//! of a raw constant, bit 0 ([`NATIVE_RAW_CBV`]) the raw constant's tag, bits 4 and
//! up 0. A ring slot's staged word holds it above the low four bits, as a raw
//! constant's does without rawbuf ([`ring_word_raw`]), so the ring copy carries
//! both. The old twin code is dormant, not removed ([`NativeHeap::twin`]): it
//! runs only with the rawbuf switch off.
//!
//! 12-20 (viewcache, `LARP_NATIVE_VIEWCACHE=1`). LARP_NATIVE_PERF timers showed ~300 ms of CPU a
//! frame on the title's threads making ~119,000 slots a frame, each from a view entry the title reuses.
//! A view is now made once in a CPU-only cache heap ([`Lane`]: 262,144 view cells,
//! 2,048 sampler cells, sharded, a clock for eviction) and copied into the slot with
//! `CopyDescriptorsSimple`; the words a slot keeps beside it (the raw constant's, the
//! remainder, the record, the twin's shift) come from the entry. The key names the
//! host resource by a number given when it was made (a host texture's serial, a host
//! copy's id), never by its address. The decode of a table entry's record is kept
//! by its record key (`decode`) and dropped when the entry ends (`view_ended`).
//!
//! Dense raw pool fills have three opt-in paths. `LARP_NATIVE_TABLECACHE`
//! reuses immutable visible blocks by contents. `LARP_NATIVE_FILLRING`
//! can put the remaining runs straight in the ring. Both enable the
//! `LARP_NATIVE_FILLBATCH` source cache and ranges copy. See TABLEFILL_PERF.md.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use larp_shader::emit::{NATIVE_RAW_CBV, native_cbv_root, native_raw_cbv};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
};

use super::host::{
    buffer_view_ok, constant_bytes, element_size, in_texture, placed_texture, srv_desc, uav_desc, view_words,
};
use super::viewcache::{self, Clock, ViewKey};
use super::{CbvReturn, RtvRecord, VIEW_TAG, View, read_record, ring};
pub(crate) use super::ring::Lease as TableLease;
use crate::host::host as host_device;
use crate::hostmem::Pool;
use crate::object::This;

mod batch;
mod tables;

pub(super) fn table_changed(start: u64, end: u64) {
    tables::changed(start, end);
}

fn tablecache_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !cfg!(feature = "replay") && pool_enabled() && rawbuf_enabled()
        && std::env::var("LARP_NATIVE_TABLECACHE").is_ok_and(|v| v.trim() == "1"))
}

fn fillring_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !cfg!(feature = "replay") && pool_enabled() && rawbuf_enabled()
        && std::env::var("LARP_NATIVE_FILLRING").is_ok_and(|v| v.trim() == "1"))
}

fn batch_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tablecache_enabled() || fillring_enabled()
        || (!cfg!(feature = "replay") && pool_enabled() && rawbuf_enabled()
            && std::env::var("LARP_NATIVE_FILLBATCH").is_ok_and(|v| v.trim() == "1")))
}

/// Whether native views are made.
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_NATIVE_DESC").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: texture views are made as real D3D12 descriptors when the title creates them (LARP_NATIVE_DESC=1)");
        }
        on
    })
}

/// 12-20 (N5 step 4). `LARP_NATIVE_UNBOUND=1` (needs `LARP_NATIVE_DESC=1`):
/// the host view heap carries one null slot after the title's slots and an
/// alternate region after that, a null slot and the raw view of the
/// alternate views' shifts (step 3), and the draws of programs that index
/// tables at run time are bound (`trusted`). Off, the heaps are what they were.
pub(crate) fn unbound_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled() && std::env::var("LARP_NATIVE_UNBOUND").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: table reads by a computed index and alternate views (LARP_NATIVE_UNBOUND=1)");
        }
        on
    })
}

/// 12-20 (grid). `LARP_NATIVE_GRID=1` (needs `LARP_NATIVE_UNBOUND=1`): a structured
/// view off its element grid is a raw primary with its remainder in the slot's
/// word in the view heaps the title writes into and the draws never bind too;
/// a twin covers the whole dwords of a view, cut at its buffer's end, and an
/// empty one is null. Off, none of that: the views are what they were.
pub(crate) fn grid_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = unbound_enabled() && std::env::var("LARP_NATIVE_GRID").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: views off their element grid are raw views in every view heap, and twins cover whole dwords (LARP_NATIVE_GRID=1)");
        }
        on
    })
}

/// 12-20 (rawbuf). `LARP_NATIVE_RAWBUF=1` (needs `LARP_NATIVE_UNBOUND=1`): the
/// primary descriptor of every structured and raw buffer view is a raw view of
/// its bytes, begun on the 16 bytes at or below its first byte, with the bytes
/// it begins early in the slot's word of the per-slot table. The native form
/// reads that view at `index * stride + remainder + byte` ([`larp_shader`]'s
/// `native_rawbuf_asked`). There is no twin region, no twin staging heap and no
/// twin copy in the ring. Typed and constant views are made as they were.
pub(crate) fn rawbuf_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = unbound_enabled() && std::env::var("LARP_NATIVE_RAWBUF").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: structured and raw buffer views are raw views with their remainder in the per-slot word, no twins (LARP_NATIVE_RAWBUF=1)");
        }
        on
    })
}

/// 12-20 (retry). `LARP_NATIVE_RETRY=1` (needs `LARP_NATIVE_DESC=1`): a view the
/// title made before the memory under it was native (a chunk not yet imported,
/// a card copy not yet made) is left as a hole, "buffer outside native memory".
/// With this the heap keeps those slots and makes them again once that memory
/// is native: once a frame when native memory has grown (only the slots whose
/// address lies in what grew), and once a frame at the first native bind that
/// meets such a hole. Off, holes stay as they were left.
pub(crate) fn retry_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled() && std::env::var("LARP_NATIVE_RETRY").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: views left outside native memory are made again when that memory becomes native (LARP_NATIVE_RETRY=1)");
        }
        on
    })
}

/// 12-20 (perf). `LARP_NATIVE_PERF=1` (needs `LARP_NATIVE_DESC=1`): the title's
/// threads do less descriptor work for the same result. A fill or a copy whose
/// slot is made already from the same view (same record generation) makes
/// nothing again; a constant view the title rewrites identically is not made
/// again; the card's copies of a heap's runs go in one `CopyDescriptors`; a
/// per-slot word is written only when it changes; the ring writes a table's
/// words in one block. A per-frame line says how long each takes. Off, all of
/// it is as it was.
pub(crate) fn perf_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled() && std::env::var("LARP_NATIVE_PERF").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: fills, copies and constant views skip what is made already, copies in runs (LARP_NATIVE_PERF=1)");
        }
        on
    })
}

/// 12-20 (viewcache). `LARP_NATIVE_VIEWCACHE=1` (needs `LARP_NATIVE_DESC=1`): each
/// distinct view is made once, in a CPU-only cache heap, and copied into the
/// slots that need it with `CopyDescriptorsSimple`; the decode of a table entry's
/// record is kept too. See `docs/VIEW_CACHE.md`. Off, the slots are made as they were.
pub(crate) fn viewcache_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled() && std::env::var("LARP_NATIVE_VIEWCACHE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("native descriptors: each distinct view is made once and copied into slots, and table entries' decodes are kept (LARP_NATIVE_VIEWCACHE=1)");
        }
        on
    })
}

/// 12-20 (perf). Where the title's threads spend time in native descriptor work.
const TIMERS: usize = 6;
const T_FILL: usize = 0;
const T_VIEW: usize = 1;
const T_COPY: usize = 2;
const T_RING: usize = 3;
const T_RECORD: usize = 4;
/// 12-20 (viewcache). Finding what a view resolves to and its key, before the cache is asked.
const T_CACHE: usize = 5;
const TIMER_NAMES: [&str; TIMERS] =
    ["table fills", "view creation", "copies", "ring copies", "per-slot records", "view cache keys"];
static NANOS: [AtomicU64; TIMERS] = [const { AtomicU64::new(0) }; TIMERS];

thread_local! {
    /// Nanoseconds spent in the timers started inside the one running, so a
    /// timer counts its own time only and the five add up.
    static INSIDE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts the time from its start to its drop in one of [`NANOS`], less what
/// timers inside it counted. Does nothing (no clock read) without the switch.
struct Timer {
    which: usize,
    began: Option<std::time::Instant>,
    outer: u64,
}

/// 12-20 (perf5). `LARP_NATIVE_TIMERS=1`: the [`Timer`]s read the clock. Apart
/// from `LARP_NATIVE_PERF` (whose skips stay on without them): two clock reads per
/// fill, view and copy were ~11% of the render threads' time in the h146 profile.
fn timers_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && std::env::var("LARP_NATIVE_TIMERS").is_ok_and(|v| v.trim() == "1"))
}

impl Timer {
    fn start(which: usize) -> Self {
        if !timers_enabled() {
            return Self { which, began: None, outer: 0 };
        }
        Self::running(which)
    }

    fn running(which: usize) -> Self {
        Self { which, began: Some(std::time::Instant::now()), outer: INSIDE.with(|c| c.replace(0)) }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let Some(began) = self.began else { return };
        let total = began.elapsed().as_nanos() as u64;
        let inside = INSIDE.with(|c| c.replace(self.outer.saturating_add(total)));
        NANOS[self.which].fetch_add(total.saturating_sub(inside), Relaxed);
    }
}

/// 12-20 (perf). The timers' line: milliseconds a frame on the title's threads
/// in each kind of native descriptor work, and the sum. Zeroed as it is read.
fn timer_text(frames: f64) -> String {
    let ms: Vec<f64> = NANOS.iter().map(|n| n.swap(0, Relaxed) as f64 / 1e6 / frames.max(1.0)).collect();
    let parts: Vec<String> = ms.iter().zip(TIMER_NAMES).map(|(m, name)| format!("{m:.2} {name}")).collect();
    format!("{:.2} ms in all ({})", ms.iter().sum::<f64>(), parts.join(", "))
}

/// 12-20 (retry). Whether the heaps keep and retry their slots left outside
/// native memory: the switch, or any test.
fn retrying() -> bool {
    cfg!(test) || retry_enabled()
}

/// 12-20 (step 4). The most title slots that get an alternate view: the
/// host's view heap is capped, and the region comes out of the title's share.
const ALT_MAX: u32 = 131_072;
/// 12-20 (typedraw). The places for raw twins of typed buffer views with
/// `LARP_NATIVE_RAWBUF` (structured and raw views are raw themselves). A slot
/// that finds the region full is counted lacking, and a draw that reads it as
/// raw bytes falls back (`twinless`), never reads a typed descriptor raw.
const RAW_ALT: u32 = 32_768;
/// The ceiling of a shader-visible host view heap and of a sampler heap.
const VIEW_CAP: u32 = 1_000_000;
const SAMPLER_CAP: u32 = 2048;

/// 12-20 (step 4). The slots of a host heap of the title heap's `kind` and
/// `count`: how many of the title's slots it holds, and how many of those
/// have an alternate view. With `unbound` a shader-visible view heap holds
/// the title's slots, one null slot, the alternate views, one more null
/// slot and the view of the shifts, so the title's share is the ceiling less
/// the other slots; a sampler
/// heap keeps its slots (a computed index is clamped to its last).
#[cfg(test)]
fn shape(kind: u32, visible: bool, count: u32, unbound: bool) -> (u32, u32) {
    shape_pool(kind, visible, count, unbound, 0)
}

/// 12-20 (pooltables, ring). As [`shape`] for a heap that also holds a ring of
/// `pool` slots for the transient pool's tables: they come out of the title's
/// share too.
#[cfg(test)]
fn shape_pool(kind: u32, visible: bool, count: u32, unbound: bool, pool: u32) -> (u32, u32) {
    shape_raw(kind, visible, count, unbound, pool, false)
}

/// 12-20 (rawbuf). As [`shape_pool`]; with `raw` the heap has no twin region
/// (`alt` 0) and the ring no twin places, so only the null slots and the view
/// of the per-slot tables come out of the title's share.
fn shape_raw(kind: u32, visible: bool, count: u32, unbound: bool, pool: u32, raw: bool) -> (u32, u32) {
    let cap = match (kind, visible) {
        (0, true) => VIEW_CAP,
        (1, true) => SAMPLER_CAP,
        _ => u32::MAX,
    };
    if !(unbound && visible && kind == 0) {
        return (count.min(cap.saturating_sub(pool)), 0);
    }
    if raw {
        // 12-20 (typedraw). A twin region for typed buffer views only: a program
        // may read the slot as raw bytes (the old binder turned such a view raw at
        // each bind), and a raw read through a typed descriptor is undefined in
        // D3D12 (CS_ResetMaterialTilesIndirectArgs, CS_GenerateRayCoords).
        let alt = count.min(RAW_ALT);
        return (count.min(cap.saturating_sub(3 + alt + pool)), alt);
    }
    let alt = count.min(ALT_MAX);
    // 12-20 (ringtwins). The ring's twins take one place for each ring slot,
    // after the main region.
    (count.min(cap.saturating_sub(3 + alt + 2 * pool)), alt)
}

/// 12-20 (ringtwins). A staged slot's word: bit 0 the slot has a twin in the
/// twin staging heap, bit 1 it holds a buffer view and has none, bits 2 and 3
/// the shift (0, 4, 8 or 12 bytes, as in a title slot's dword).
const STAGED_TWIN: u32 = 1;
const STAGED_NONE: u32 = 2;
// A shift in bits 2..3 always carries STAGED_TWIN. A bare 4 is
// reserved for a logical CBV with no staging descriptor. Both word
// decoders produce zero for it.
const STAGED_ROOT: u32 = 4;

fn material_runs(words: &[AtomicU32], mut copy: impl FnMut(u32, u32)) {
    let mut start = 0;
    for (i, w) in words.iter().enumerate() {
        if w.load(Relaxed) == STAGED_ROOT {
            let i = i as u32;
            if start < i {
                copy(start, i - start);
            }
            start = i + 1;
        }
    }
    if start < words.len() as u32 {
        copy(start, words.len() as u32 - start);
    }
}

#[cfg(test)]
mod root_run_tests {
    use super::*;

    #[test]
    fn descriptor_copies_skip_root_cbv_positions() {
        let words: Vec<AtomicU32> = [0, 0, STAGED_ROOT, 0, STAGED_ROOT, STAGED_ROOT, 0, 0]
            .into_iter().map(AtomicU32::new).collect();
        let mut runs = Vec::new();
        material_runs(&words, |at, len| runs.push((at, len)));
        assert_eq!(runs, [(0, 2), (3, 1), (6, 2)]);
        let all: Vec<AtomicU32> = (0..3).map(|_| AtomicU32::new(STAGED_ROOT)).collect();
        runs.clear();
        material_runs(&all, |at, len| runs.push((at, len)));
        assert!(runs.is_empty());
    }
}

/// 12-20 (ringtwins). The dword of the per-slot table for a ring slot whose
/// staged slot has the word `staged`, when its twin is copied to the ring's
/// twin place `field`: as a title slot's (shift, and the field from bit 4).
/// 12-20. A raw constant's word is staged above the low four bits so
/// neither its tag nor its shift can be mistaken for a twin or a hole.
fn ring_word(staged: u32, field: u32) -> u32 {
    if staged & STAGED_TWIN != 0 { (staged & 0xC) | (field << 4) } else { staged >> 4 }
}

/// 12-20 (rawbuf). The dword of the per-slot table for a ring slot whose staged
/// slot has the word `staged`, when the primaries are raw: no twin place, so the
/// word the slot was staged with (a remainder in bits 2..3 and, for a raw
/// constant, the tag in bit 0), held above the low four bits as [`ring_word`]
/// does for a slot with no twin.
fn ring_word_raw(staged: u32) -> u32 {
    staged >> 4
}

/// 12-20 (ringtwins). A staged word went from `old` to `new`: `lacking` counts the
/// slots whose word says a buffer view with no twin.
fn count_lacking(lacking: &AtomicU32, old: u32, new: u32) {
    match (old & STAGED_NONE != 0, new & STAGED_NONE != 0) {
        (false, true) => {
            lacking.fetch_add(1, Relaxed);
        }
        (true, false) => {
            let _ = lacking.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
        }
        _ => {}
    }
}

/// 12-20 (ringtwins). The offset of the first of `count` staged slots from
/// `place` that holds a buffer view and has no twin.
fn staged_first_lacking(words: &[AtomicU32], place: u32, count: u32) -> Option<u32> {
    let end = (place as usize).saturating_add(count as usize).min(words.len());
    let from = (place as usize).min(end);
    words[from..end].iter().position(|w| w.load(Relaxed) & STAGED_NONE != 0).map(|k| k as u32)
}

/// 12-20 (pooltables). `LARP_NATIVE_POOLTABLES=1` (needs `LARP_NATIVE_DESC=1`):
/// the transient pool's descriptor tables are native. Off, no heap holds pool
/// slots and no staging heap or ring is made.
pub(crate) fn pool_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled() && std::env::var("LARP_NATIVE_POOLTABLES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "native descriptors: the transient pool's tables are real descriptors in a staging heap, copied into a per-frame ring of the title's view heap when a draw binds one (LARP_NATIVE_POOLTABLES=1)"
            );
        }
        on
    })
}

// Direct fills reserve space for every fill, including tables never bound.
// Round the measured ~380k to six 64K blocks per frame. Retain a quarter
// million title slots even if queued frames won't all fit in one heap.
fn direct_ring_slots(asked: Option<u32>, frames: u32, cache: bool) -> u32 {
    let ceiling = VIEW_CAP - 262_144 - RAW_ALT - 3 - if cache { tables::SIZE } else { 0 };
    asked.unwrap_or_else(|| frames.saturating_mul(393_216)).clamp(1, ceiling)
}

/// The old bind-time ring keeps its original size and shared budget.
/// Direct fills take an independent ring in addition to the cache.
fn ring_slots_wanted() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        let asked = std::env::var("LARP_NATIVE_RINGSLOTS").ok().and_then(|v| v.trim().parse::<u32>().ok());
        if fillring_enabled() {
            // Two full measured frames already exceed the available space.
            return direct_ring_slots(asked, crate::native_present::latency(2), tablecache_enabled());
        }
        asked.unwrap_or(131_072).clamp(1, VIEW_CAP / 2)
    })
}

/// Preserve at least the default fallback ring (or the smaller request).
/// With a larger reservation, share that budget before displacing title slots.
fn pool_partition(pool: u32, cache: bool, direct: bool) -> (u32, u32) {
    if !cache {
        return (pool, pool);
    }
    let ring = if direct { pool } else { pool.min(131_072).max(pool.saturating_sub(tables::SIZE)) };
    (ring, ring + tables::SIZE)
}

/// 12-20 (ring). The most pool slots the staging heap holds: 4,194,304 (a pool
/// of 128 MiB at 32 bytes a slot, and 128 MiB of staging). The title's pool
/// seen is 27 MiB; a pool bigger than this has its later slots in no heap.
const STAGING_MAX: u32 = 4_194_304;

/// 12-20 (pooltables). A shader-visible view heap of at least this many slots
/// is "the title's main view heap" that takes the pool: the one that is bigger
/// than the host's ceiling already, so it fills a host heap whatever it holds.
const POOL_CLAIM_MIN: u32 = 500_000;

/// 12-20 (pooltables, ring). The ring slots a new heap takes (and with them the
/// pool): `wanted` of them if the switch is `on`, the heap is a
/// shader-visible view heap big enough and no heap has them (`taken`); else none.
fn pool_for(on: bool, kind: u32, visible: bool, count: u32, taken: bool, wanted: u32) -> u32 {
    if on && kind == 0 && visible && count >= POOL_CLAIM_MIN && !taken { wanted } else { 0 }
}

/// What the title created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Srv,
    Uav,
    Rtv,
    Dsv,
    Cbv,
    Sampler,
}
const KINDS: usize = 6;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const KIND_NAMES: [&str; KINDS] = ["shader", "unordered", "target", "depth", "constant", "sampler"];

/// What became of a view: made natively, or why it was left to the old path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Native,
    /// A buffer view: needs the buffer to be a real resource (milestone N3).
    Buffer,
    /// No resource at all (a null view), or no texture object.
    NoResource,
    /// The texture has no host texture yet: it gets one at first use.
    NoHostTexture,
    /// The host refuses the view (format or shape not fitting), or the
    /// record changed while it was made.
    Refused,
    /// A view of memory the title placed, which the texture registry or the
    /// mip handles own, or one that names no texture.
    Placed,
    /// Not in a title heap this knows, or its host heap could not be made.
    NoHeap,
    /// Samplers are made now (step 2): never produced, kept so the line's
    /// reasons keep their order.
    #[allow(dead_code)]
    Sampler,
    /// A constant buffer view the host cannot take: its address is not on
    /// 256 bytes on the host.
    Constant,
    /// A buffer view or constant buffer view whose range is not wholly in
    /// one native extent of `crate::nativemem`.
    Outside,
    /// A buffer view in a native extent that the host takes only in another
    /// shape: not on an element of the extent's buffer, a typeless typed
    /// format, a counter not on 4096 bytes or not in the view's extent.
    Misfit,
}
const WHYS: usize = 11;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const WHY_NAMES: [&str; WHYS] = [
    "native",
    "buffer (no description or no buffer object)",
    "no resource",
    "no host texture yet",
    "refused by host",
    "placed or mip handle",
    "no host heap",
    "sampler (made now)",
    "constant buffer (not on 256 bytes)",
    "buffer outside native memory",
    "buffer view off its element or counter grid",
];

/// 12-20 (step 3). Why a buffer view the host takes only in another shape
/// was not made as the title wrote it: counted apart from [`Why::Misfit`], which
/// says only that it was one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    /// A structured view whose first byte is not a whole element of its stride.
    GridStructured,
    /// A raw view whose first byte is not on a dword.
    GridRaw,
    /// A typed view whose first byte is not a whole element of its format.
    GridTyped,
    /// A raw view that does not begin on 16 bytes.
    Start16,
    /// A raw view with a format or a stride, or a bad description.
    Shape,
    /// A structured view with a format, or a stride the host does not take.
    Stride,
    /// A typed view: a typeless or sizeless format, or one a buffer view cannot use.
    Typed,
    /// A counter not on 4096 bytes, not in the view's extent, or on a view with no stride.
    Counter,
    /// The view's range passes the host buffer's end, or is empty.
    Range,
    /// An unordered or shader view of bytes that are not whole dwords, read raw.
    Dwords,
    /// 12-20 (pooltables). A buffer view in the pool's slots, which have no alternate view.
    PoolTwin,
}
const FITS: usize = 11;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const FIT_NAMES: [&str; FITS] = [
    "structured, first byte not on an element",
    "raw, first byte not on a dword",
    "typed, first byte not on an element",
    "raw, not on 16 bytes",
    "raw with a format or stride",
    "structured, format or stride not taken",
    "typed, format not usable",
    "counter",
    "range past the buffer or empty",
    "not whole dwords",
    "buffer view in a pool table (no alternate view there)",
];

/// Counts a buffer view that the host takes only in another shape, and says so.
fn misfit(fit: Fit) -> Why {
    COUNTS.fits[fit as usize].fetch_add(1, Relaxed);
    Why::Misfit
}

/// 12-20 (step 3). A row of the tables of slots left: the kinds of views,
/// and the slots that hold no view record of the title's at all.
const ROWS: usize = KINDS + 1;
const NO_RECORD: usize = KINDS;

/// A hole's reason as one number: its row (the kind) and its [`Why`].
fn hole_code(row: usize, why: Why) -> u16 {
    (row * WHYS + why as usize) as u16
}

/// 12-20 (step 3). Things counted by one name each, apart from the views:
/// where a table filled in no heap of ours lies (the tables, then their
/// slots), and why copied slots were left that are not a hole of the source's.
#[derive(Clone, Copy)]
#[repr(usize)]
enum Spot {
    /// Tables in the transient pool (`crate::heapfeed::transient_pool`).
    PoolTables,
    /// In the range of a title heap of ours, past the slots the host heap holds.
    PastTables,
    /// In a native extent of title memory that is not the transient pool.
    ExtentTables,
    /// Anywhere else.
    OtherTables,
    PoolSlots,
    PastSlots,
    ExtentSlots,
    OtherSlots,
    /// A fill whose layout could not be read.
    FillNoLayout,
    /// Slots of a fill that were zeros: null, neither made nor left.
    FillNull,
    /// Copied slots: the destination in no heap, past the host's slots, the
    /// source in no heap, or a source slot the title never wrote.
    CopyDstOut,
    CopyDstPast,
    CopySrcOut,
    CopySrcUnwritten,
    /// 12-20 (pooltables). Tables the fill wrote in the pool's native slots,
    /// the slots of them made, the slots left, and the made ones that
    /// replaced a native slot of an earlier fill (a recycled page).
    PoolFilled,
    PoolMade,
    PoolLeft,
    PoolReplaced,
    /// 12-20 (nulls). Slots made as a native null descriptor: the title's view
    /// of no resource (shader or unordered).
    NullMade,
    /// 12-20 (perf). Slots a fill found made already from the same view, slots
    /// a copy found made already, constant views the title rewrote identically.
    /// Each is counted as made too, as it was before; these say how many were free.
    FillSkipped,
    CopySkipped,
    ViewSkipped,
}
const SPOTS: usize = Spot::ViewSkipped as usize + 1;
// Keep the last variant last: the count above is its place.

/// Views counted by kind and outcome, and slots by outcome (copied by the
/// card's own copy, made again one by one, left to the old path; made or
/// left by the title's own table fill, and tables it filled that lie in no
/// heap of ours; null descriptors written). 12-20 (step 3): also the slots
/// the fills and the copies left, by the row and the reason of the view that
/// was left, the causes of the buffer views off their grid, and [`Spot`]s.
pub(crate) struct Counts {
    views: [[AtomicU64; WHYS]; KINDS],
    copies: [AtomicU64; COPIES],
    fills: [[AtomicU64; WHYS]; ROWS],
    left: [[AtomicU64; WHYS]; ROWS],
    fits: [AtomicU64; FITS],
    spots: [AtomicU64; SPOTS],
}

/// What [`Counts::take_more`] returns.
type More = ([[u64; WHYS]; ROWS], [[u64; WHYS]; ROWS], [u64; FITS], [u64; SPOTS]);

impl Counts {
    const fn new() -> Self {
        Self {
            views: [const { [const { AtomicU64::new(0) }; WHYS] }; KINDS],
            copies: [const { AtomicU64::new(0) }; COPIES],
            fills: [const { [const { AtomicU64::new(0) }; WHYS] }; ROWS],
            left: [const { [const { AtomicU64::new(0) }; WHYS] }; ROWS],
            fits: [const { AtomicU64::new(0) }; FITS],
            spots: [const { AtomicU64::new(0) }; SPOTS],
        }
    }

    fn view(&self, kind: Kind, why: Why) {
        self.views[kind as usize][why as usize].fetch_add(1, Relaxed);
    }

    /// A slot of a table fill left to the old path, for `why`.
    fn fill_left(&self, row: usize, why: Why) {
        self.fills[row][why as usize].fetch_add(1, Relaxed);
    }

    /// A copied slot left to the old path, for `why`.
    fn copy_left(&self, row: usize, why: Why) {
        self.left[row][why as usize].fetch_add(1, Relaxed);
    }

    fn spot(&self, spot: Spot, by: u64) {
        self.spots[spot as usize].fetch_add(by, Relaxed);
    }

    /// The counts since the last call, zeroed.
    #[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
    fn take(&self) -> ([[u64; WHYS]; KINDS], [u64; COPIES]) {
        let views = std::array::from_fn(|k| std::array::from_fn(|w| self.views[k][w].swap(0, Relaxed)));
        let copies = std::array::from_fn(|c| self.copies[c].swap(0, Relaxed));
        (views, copies)
    }

    /// The counts of step 3 since the last call, zeroed.
    fn take_more(&self) -> More {
        let grid = |a: &[[AtomicU64; WHYS]; ROWS]| -> [[u64; WHYS]; ROWS] {
            std::array::from_fn(|k| std::array::from_fn(|w| a[k][w].swap(0, Relaxed)))
        };
        (
            grid(&self.fills),
            grid(&self.left),
            std::array::from_fn(|f| self.fits[f].swap(0, Relaxed)),
            std::array::from_fn(|s| self.spots[s].swap(0, Relaxed)),
        )
    }
}

/// The reasons of a row of slots left, per frame, for the report: only those
/// that happened. `row` 0..KINDS name the kind, the last row no view record.
fn left_text(m: &[[u64; WHYS]; ROWS], frames: f64) -> String {
    let mut parts = Vec::new();
    for (k, row) in m.iter().enumerate() {
        for (w, &n) in row.iter().enumerate().skip(1) {
            if n != 0 {
                let kind = if k == NO_RECORD { "no view record" } else { KIND_NAMES[k] };
                parts.push(format!("{:.1} {} ({})", n as f64 / frames, kind, WHY_NAMES[w]));
            }
        }
    }
    if parts.is_empty() { "none".to_string() } else { parts.join(", ") }
}

static COUNTS: Counts = Counts::new();

// 12-20. Claim a slot once per pair of return addresses and keep it
// across reports. Count refusals and raw SRVs separately for that pair.
struct CbvCallers {
    image: std::ops::Range<usize>,
    frames: &'static [(usize, usize)],
    places: [(AtomicU64, [AtomicU64; 2]); 32],
    other: [AtomicU64; 2],
}

impl CbvCallers {
    fn new(image: std::ops::Range<usize>, frames: &'static [(usize, usize)]) -> Self {
        Self { image, frames, places: Default::default(), other: Default::default() }
    }

    // 12-20. The low 32 bits identify the device call. The high 32
    // identify the binder behind a shared helper, when known.
    fn key(&self, CbvReturn(mut slot): CbvReturn) -> u64 {
        if slot.is_null() {
            return 0;
        }
        // SAFETY: 12-20. The entry point handed us its live return slot.
        let first = unsafe { slot.read() };
        if !self.image.contains(&first) {
            return 0;
        }
        let mut caller = first;
        for &(at, words) in self.frames {
            if caller == self.image.start + at {
                slot = slot.wrapping_add(words);
                // SAFETY: 12-20. Only advance at a verified return address
                // by the exact size of its frame, including the call.
                caller = unsafe { slot.read() };
            }
        }
        let mut key = (first - self.image.start) as u64;
        if caller != first && self.image.contains(&caller) {
            key |= ((caller - self.image.start) as u64) << 32;
        }
        key
    }

    fn count(&self, caller: CbvReturn, raw: bool) {
        let which = usize::from(raw);
        let pair = self.key(caller);
        if pair != 0 {
            for (at, count) in &self.places {
                let key = match at.load(Relaxed) {
                    0 => at.compare_exchange(0, pair, Relaxed, Relaxed).err().unwrap_or(pair),
                    key => key,
                };
                if key == pair {
                    count[which].fetch_add(1, Relaxed);
                    return;
                }
            }
        }
        self.other[which].fetch_add(1, Relaxed);
    }

    fn take(&self, raw: bool) -> Vec<(u64, u64)> {
        let which = usize::from(raw);
        let mut places = Vec::new();
        for (at, count) in &self.places {
            let n = count[which].swap(0, Relaxed);
            if n != 0 {
                places.push((at.load(Relaxed), n));
            }
        }
        let other = self.other[which].swap(0, Relaxed);
        if other != 0 {
            places.push((0, other));
        }
        places.sort_unstable_by_key(|&(_, n)| std::cmp::Reverse(n));
        places
    }
}

static CBV_CALLERS: OnceLock<CbvCallers> = OnceLock::new();

/// 12-20. Called at load time for LARP_NATIVE_CBV, before device creation.
///
/// # Safety
/// 12-20. Each image-relative return address in `frames` must have
/// its caller's return slot that many words above it on the stack.
pub unsafe fn count_cbv_callers(base: usize, image_size: usize, frames: &'static [(usize, usize)]) {
    if enabled() {
        CBV_CALLERS.get_or_init(|| CbvCallers::new(base..base + image_size, frames));
        if native_raw_cbv() {
            tracing::info!("LARP_NATIVE_CBV makes off-grid constant views as raw SRVs for native bindings");
        } else {
            tracing::info!("LARP_NATIVE_CBV needs LARP_NATIVE_UNBOUND=1 for raw constant views");
        }
    } else {
        tracing::info!("LARP_NATIVE_CBV changes upload alignment only. Native views and refusal counts need LARP_NATIVE_DESC=1.");
    }
}

pub(crate) fn counting_cbv_callers() -> bool {
    CBV_CALLERS.get().is_some()
}

const COPY_FAST: usize = 0;
const COPY_REMADE: usize = 1;
const COPY_LEFT: usize = 2;
/// Slots the title's table fill wrote that are native now, slots it wrote
/// that are not, and fills of a table that lies in no heap of ours.
const FILL_MADE: usize = 3;
const FILL_LEFT: usize = 4;
const FILL_NO_HEAP: usize = 5;
/// Null descriptors written (a heap made, or a slot no longer native).
const NULLED: usize = 6;
/// Alternate (raw) views made beside a buffer view, and buffer views whose
/// alternate the host could not make (left null).
const TWIN_MADE: usize = 7;
const TWIN_LEFT: usize = 8;
/// 12-20 (types). Records of what a slot holds written for a slot that was
/// made (the word is not 0: a buffer view or a constant view on a Radeon), and
/// records cleared again when such a slot stopped being native.
const META_MADE: usize = 9;
const META_NULLED: usize = 10;
const COPIES: usize = 11;

/// 12-20 (step 4). What a trusted table read could have got wrong, since the
/// last report. `HOLES` adds up, per draw bound without a span check, the slots
/// of its heap the title wrote a view into that are not native: a read of
/// one finds a null view. `DROPPED` counts native slots that the title wrote
/// over with a view left to the old path.
static HOLES: AtomicU64 = AtomicU64::new(0);
/// 12-20 (retry). Slots left outside native memory that were made again
/// (tried, made, and the ones still left by the reason they are left for),
/// since the last report; the passes made, by what asked for them (native
/// memory grew, a draw met a hole).
///
/// 12-20 (texretry). Tried and made are counted by the reason the slot was left
/// for (the index of [`Why`]); passes have a third cause: a texture got its host copy.
static RETRIED: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];
static RETRY_MADE: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];
static RETRY_LEFT: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];
static RETRY_PASSES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// 12-20 (retry). The same counts since the start, which the line every 300
/// frames says and never zeroes: passes by cause (native memory grew, a draw
/// met a hole, a texture got its host copy), then tried and made for slots left
/// outside native memory, then tried and made for slots left with no host texture.
static RETRY_ALL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const ALL_TRIED: [usize; WHYS] = retry_all_at(false);
const ALL_MADE: [usize; WHYS] = retry_all_at(true);

/// 12-20 (texretry). Where in [`RETRY_ALL`] the tried (or made) count of a
/// reason lies; 0 (a pass count, never added to by this) for a reason not kept.
const fn retry_all_at(made: bool) -> [usize; WHYS] {
    let mut at = [0; WHYS];
    at[Why::Outside as usize] = if made { 4 } else { 3 };
    at[Why::NoHostTexture as usize] = if made { 6 } else { 5 };
    at
}

/// 12-20 (texretry). The reasons a slot is kept for a retry for: the memory
/// under its buffer is not native yet, or its texture has no host copy yet.
fn kept_why(why: Why) -> bool {
    matches!(why, Why::Outside | Why::NoHostTexture)
}

/// 12-20 (texretry). What asks for a retry, and so which kept slots are looked at.
enum Ask<'a> {
    /// Native memory grew over these ranges (any if none): the slots left
    /// outside native memory whose buffer lies in them.
    Memory(Option<&'a [(usize, usize)]>),
    /// These textures (sorted) got their host copy: the slots that name them.
    Textures(&'a [usize]),
    /// A draw met a hole: every slot left outside native memory, and every one
    /// whose texture has a host copy now (or has been refused one).
    Draw,
}

/// 12-20 (texretry). The title textures that got a host copy since the last
/// retry pass, put here from where the copy is made (under that texture's lock:
/// nothing else is taken there) and read once a frame by [`retry_tick`].
static TEXTURES_MADE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// 12-20 (texretry). Title texture `resource` was given its host copy: the
/// slots left for want of it are made again at the next [`retry_tick`].
pub(crate) fn texture_grew(resource: usize) {
    // A new host serial invalidates previously published tables even when
    // the separate retry pass for missing descriptors is disabled.
    tables::object_changed(resource);
    if retry_enabled() {
        TEXTURES_MADE.lock().unwrap_or_else(|e| e.into_inner()).push(resource);
    }
}

pub(crate) fn texture_retired(resource: usize) {
    tables::object_changed(resource);
}

/// 12-20 (texretry). The texture a view names (the resource address), if any.
fn texture_named(view: &View) -> Option<u64> {
    match view {
        View::Shader(r, _) | View::Unordered(r, _, _) => Some(*r as u64).filter(|&r| r != 0),
        View::Placed(false, ..) => match placed_texture(view) {
            Some(View::Shader(r, _)) => Some(r as u64).filter(|&r| r != 0),
            _ => None,
        },
        _ => None,
    }
}

/// 12-20 (retry). The line every 300 frames, at info, even when every count is
/// zero, and even with the switch off (then it says so, so a run without
/// `LARP_NATIVE_RETRY=1` cannot be mistaken for one where nothing needed a retry).
pub(crate) fn retry_line(frame: u64) {
    if !enabled() || frame == 0 || frame % 300 != 0 {
        return;
    }
    tracing::info!("{}", retry_line_text(frame, retry_enabled(), &RETRY_ALL.each_ref().map(|n| n.load(Relaxed)), kept_now()));
}

/// 12-20 (retry). How many slots, in all heaps, are kept for a retry now.
fn kept_now() -> usize {
    HEAPS.read().unwrap_or_else(|e| e.into_inner()).iter().map(|h| h.left_count()).sum()
}

/// 12-20 (retry). The text of [`retry_line`]: `all` is passes for native
/// memory growing, for a draw meeting a hole, for a texture getting its host
/// copy; then slots tried and made, for each of the two reasons kept.
fn retry_line_text(frame: u64, on: bool, all: &[u64; 7], kept: usize) -> String {
    if !on {
        return format!("native descriptors frame {frame}, retry of views left for a retry: OFF (set LARP_NATIVE_RETRY=1 with LARP_NATIVE_DESC=1)");
    }
    format!(
        "native descriptors frame {frame}, retry of views left for a retry: passes since the start (native memory grew {}, a draw met a hole {}, \
         a texture got its host copy {}), {}: tried {}, made {}; {}: tried {}, made {}; kept for a retry now {kept}",
        all[0],
        all[1],
        all[2],
        WHY_NAMES[Why::Outside as usize],
        all[3],
        all[4],
        WHY_NAMES[Why::NoHostTexture as usize],
        all[5],
        all[6]
    )
}

/// 12-20 (retry). The address of the buffer a view names.
fn view_base(view: &View) -> Option<u64> {
    match view {
        View::Constant(address, _) => Some(*address),
        _ => buffer_of(view).map(|(base, ..)| base),
    }
}

/// 12-20 (retry). Whether `address` lies in one of `ranges` (any if none).
fn in_ranges(address: u64, ranges: Option<&[(usize, usize)]>) -> bool {
    let at = address as usize;
    ranges.is_none_or(|all| all.iter().any(|&(from, to)| from <= at && at < to))
}

/// 12-20 (retry). Once a frame, on the thread that submits: if native memory
/// has grown since the last look (a chunk imported, a card copy completed),
/// makes again the slots left outside native memory whose buffer lies in what
/// grew. One load when nothing has.
pub(crate) fn retry_tick() {
    if !retry_enabled() {
        return;
    }
    retry_memory();
    retry_textures();
}

/// 12-20 (texretry). The textures that got a host copy since the last look: the
/// slots left with no host texture that name them are made again.
fn retry_textures() {
    let mut made = std::mem::take(&mut *TEXTURES_MADE.lock().unwrap_or_else(|e| e.into_inner()));
    if made.is_empty() {
        return;
    }
    made.sort_unstable();
    made.dedup();
    RETRY_PASSES[2].fetch_add(1, Relaxed);
    RETRY_ALL[2].fetch_add(1, Relaxed);
    let heaps: Vec<Arc<NativeHeap>> = HEAPS.read().unwrap_or_else(|e| e.into_inner()).clone();
    for heap in &heaps {
        if heap.left_count() != 0 {
            heap.retry(Ask::Textures(&made));
        }
    }
}

/// 12-20 (retry). The slots left outside native memory, if it has grown.
fn retry_memory() {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::nativemem::growth();
    if SEEN.swap(now, Relaxed) == now {
        return;
    }
    let grown = crate::nativemem::take_grown();
    let ranges = match &grown {
        crate::nativemem::Grown::Nothing => return,
        crate::nativemem::Grown::Ranges(all) => Some(all.as_slice()),
        crate::nativemem::Grown::Everywhere => None,
    };
    RETRY_PASSES[0].fetch_add(1, Relaxed);
    RETRY_ALL[0].fetch_add(1, Relaxed);
    // The list is copied first: making a view looks heaps up again.
    let heaps: Vec<Arc<NativeHeap>> = HEAPS.read().unwrap_or_else(|e| e.into_inner()).clone();
    for heap in &heaps {
        if heap.left_count() != 0 {
            heap.retry(Ask::Memory(ranges));
        }
    }
}

/// 12-20 (retry). The retry counts since the last call, zeroed, as text:
/// None when there were none and nothing is kept.
fn retry_text() -> Option<String> {
    let tried_by: Vec<String> = (0..WHYS)
        .filter_map(|w| {
            let (tried, made) = (RETRIED[w].swap(0, Relaxed), RETRY_MADE[w].swap(0, Relaxed));
            (tried != 0).then(|| format!("{} tried {tried} made {made}", WHY_NAMES[w]))
        })
        .collect();
    let passes = RETRY_PASSES.each_ref().map(|p| p.swap(0, Relaxed));
    let left: Vec<String> = (0..WHYS)
        .filter_map(|w| {
            let n = RETRY_LEFT[w].swap(0, Relaxed);
            (n != 0).then(|| format!("{} {n}", WHY_NAMES[w]))
        })
        .collect();
    let kept: usize = HEAPS.read().unwrap_or_else(|e| e.into_inner()).iter().map(|h| h.left_count()).sum();
    if tried_by.is_empty() && passes == [0; 3] && kept == 0 {
        return None;
    }
    Some(format!(
        "retry of views left for a retry: passes (native memory grew {}, a draw met a hole {}, a texture got its host copy {}), by reason {}, \
         still left after a try: {}; kept for a retry now {kept}",
        passes[0],
        passes[1],
        passes[2],
        if tried_by.is_empty() { "none tried".to_string() } else { tried_by.join(", ") },
        if left.is_empty() { "none".to_string() } else { left.join(", ") }
    ))
}
/// 12-20 (twins). Buffer views that got no alternate view because the
/// region had no place left, since the last report.
static TWIN_FULL: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// 12-20 (ringtwins). Twins copied into the ring's twin region: since the last
/// report, and in all.
static RING_TWINS: AtomicU64 = AtomicU64::new(0);
static RING_TWINS_ALL: AtomicU64 = AtomicU64::new(0);
/// 12-20 (rawbuf). Buffer views made as raw primaries, by kind ([`RAW_KIND_NAMES`]):
/// since the last report.
static RAW_MADE: [AtomicU64; RAW_KINDS] = [const { AtomicU64::new(0) }; RAW_KINDS];

/// 12-20 (rawbuf). The raw primaries made since the last call, per frame, as
/// text by kind; None when none were made.
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn raw_made_text(frames: f64) -> Option<String> {
    let made: Vec<u64> = RAW_MADE.iter().map(|n| n.swap(0, Relaxed)).collect();
    raw_made_line(&made, frames)
}

#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn raw_made_line(made: &[u64], frames: f64) -> Option<String> {
    if made.iter().all(|&n| n == 0) {
        return None;
    }
    let parts: Vec<String> = made.iter().zip(RAW_KIND_NAMES).map(|(&n, name)| format!("{name} {:.1}", n as f64 / frames)).collect();
    Some(format!("  native descriptors per frame, buffer views made raw: {}", parts.join(", ")))
}

/// 12-20 (ringtwins). The draws and dispatches that fell back for a table that
/// has a Hole or a slot with no twin, since the last look: by main heap (0) or
/// ring (1) table, then by the view's row ([`row_of`], or [`NO_RECORD`]) and,
/// for a Hole, the reason it was left.
static FALL_HOLE: [[[AtomicU64; WHYS]; ROWS]; 2] = [const { [const { [const { AtomicU64::new(0) }; WHYS] }; ROWS] }; 2];
static FALL_TWIN: [[AtomicU64; ROWS]; 2] = [const { [const { AtomicU64::new(0) }; ROWS] }; 2];

/// 12-20 (ringtwins). A draw fell back for a Hole in a table (`ring`: a pool
/// table, copied into the ring): the reason code the slot was left with, if
/// the slot was one this layer left (else the title's view was never seen).
fn note_hole(ring: bool, code: Option<u16>) {
    let (row, why) = code.map_or((NO_RECORD, 0), |c| {
        let (row, why) = hole_of(c);
        (row, why as usize)
    });
    FALL_HOLE[usize::from(ring)][row][why].fetch_add(1, Relaxed);
}

/// 12-20 (ringtwins). A draw fell back for a slot with no twin, of view row `row`.
fn note_twin(ring: bool, row: usize) {
    FALL_TWIN[usize::from(ring)][row.min(NO_RECORD)].fetch_add(1, Relaxed);
}

fn row_name(row: usize) -> &'static str {
    if row == NO_RECORD { "no view record" } else { KIND_NAMES[row] }
}

/// 12-20 (ringtwins). The falls back since the last call for a Hole or a missing
/// twin, as text, by main heap or ring table and view kind (zeroed); None when
/// there were none.
pub(crate) fn fallback_split() -> Option<String> {
    let mut parts = Vec::new();
    for (ring, table) in ["main-heap", "ring"].into_iter().enumerate() {
        for row in 0..ROWS {
            for why in 0..WHYS {
                let n = FALL_HOLE[ring][row][why].swap(0, Relaxed);
                if n != 0 {
                    let why = if why == 0 { "view never seen by the layer" } else { WHY_NAMES[why] };
                    parts.push(format!("Hole in {table} tables: {} ({why}) {n}", row_name(row)));
                }
            }
        }
    }
    for (ring, table) in ["main-heap", "ring"].into_iter().enumerate() {
        for row in 0..ROWS {
            let n = FALL_TWIN[ring][row].swap(0, Relaxed);
            if n != 0 {
                parts.push(format!("twin missing in {table} tables: {} {n}", row_name(row)));
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// 12-20 (ringtwins). Said every 300 frames: for each heap with the twin
/// regions, the main region's places in use and high-water, the slots of the
/// title and of the pool that hold a buffer view with no twin, and the ring's
/// twin places (one for each ring slot): the ring in use now, its high-water
/// (the places that can hold a twin), and the twins copied in all.
pub(crate) fn twin_line(frame: u64) {
    if !unbound_enabled() || frame == 0 || frame % 300 != 0 {
        return;
    }
    let heaps = HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for (n, heap) in heaps.iter().filter(|h| h.roomy()).enumerate() {
        let (lacking, (used, high, region)) = heap.twin_report();
        let (pool_lacking, (ring_used, ring_high, ring_size)) = heap.ring_twin_report();
        tracing::info!(
            "native descriptors frame {frame}, twin regions of view heap {n}: main region {used} of {region} places in use, high-water {high}, \
             {lacking} title buffer-view slots without a twin; ring region {ring_size} places (one for each ring slot), ring in use now {ring_used}, \
             high-water {ring_high}, {} twins copied in all; {pool_lacking} pool buffer-view slots without a twin",
            RING_TWINS_ALL.load(Relaxed)
        );
    }
}

/// The counts of [`trusted`] since the last call, zeroed: the holes seen by
/// the draws bound on trust, and the native slots dropped.
pub(crate) fn take_trust() -> (u64, u64) {
    (HOLES.swap(0, Relaxed), DROPPED.swap(0, Relaxed))
}

/// The report's line (all builds, 12-20): per frame, views made natively
/// and views left to the old path, by kind and reason.
pub(crate) fn line(frames: f64) {
    if !enabled() {
        return;
    }
    let (views, copies) = COUNTS.take();
    if retry_enabled() && let Some(text) = retry_text() {
        tracing::info!("  native descriptors, {text}");
    }
    for (k, row) in views.iter().enumerate() {
        let total: u64 = row.iter().sum();
        if total == 0 {
            continue;
        }
        let left: Vec<String> = (1..WHYS)
            .filter(|&w| row[w] != 0)
            .map(|w| format!("{:.1} {}", row[w] as f64 / frames, WHY_NAMES[w]))
            .collect();
        tracing::info!(
            "  native descriptors per frame, {} views: {:.1} made natively, left to the old path: {}",
            KIND_NAMES[k],
            row[0] as f64 / frames,
            if left.is_empty() { "none".to_string() } else { left.join(", ") }
        );
    }
    if let Some(callers) = CBV_CALLERS.get() {
        for (raw, label) in [(false, "off 256 bytes"), (true, "made as raw SRVs")] {
            let places: Vec<_> = callers
                .take(raw)
                .into_iter()
                .map(|(at, n)| {
                    let name = match (at as u32, at >> 32) {
                        (0, _) => "other".to_owned(),
                        (direct, 0) => format!("title+{direct:#x}"),
                        (direct, binder) => format!("title+{direct:#x} from title+{binder:#x}"),
                    };
                    format!("{name} {:.1}", n as f64 / frames)
                })
                .collect();
            if !places.is_empty() {
                tracing::info!(
                    "  native descriptors per frame, constant views {label} by return address: {}",
                    places.join(", ")
                );
            }
        }
    }
    tracing::info!(
        "  native descriptors per frame, copied slots: {:.1} by the card's copy, {:.1} made again, {:.1} left to the old path",
        copies[COPY_FAST] as f64 / frames,
        copies[COPY_REMADE] as f64 / frames,
        copies[COPY_LEFT] as f64 / frames
    );
    tracing::info!(
        "  native descriptors per frame, the title's table fills: {:.1} slots made natively, {:.1} slots left to the old path, \
         {:.1} tables in no heap of ours; {:.1} null descriptors written",
        copies[FILL_MADE] as f64 / frames,
        copies[FILL_LEFT] as f64 / frames,
        copies[FILL_NO_HEAP] as f64 / frames,
        copies[NULLED] as f64 / frames
    );
    if unbound_enabled() {
        tracing::info!(
            "  native descriptors per frame, alternate (raw) views of buffer views: {:.1} made, {:.1} left null \
             ({:.1} of them for want of a place in the region)",
            copies[TWIN_MADE] as f64 / frames,
            copies[TWIN_LEFT] as f64 / frames,
            TWIN_FULL.swap(0, Relaxed) as f64 / frames
        );
        // 12-20 (types). The records a program that reads what a heap-root view
        // holds finds: written per frame, cleared per frame, and the slots that
        // hold one now, by heap.
        tracing::info!(
            "  native descriptors per frame, records of what a slot holds (stride, integer format): {:.1} written, {:.1} cleared",
            copies[META_MADE] as f64 / frames,
            copies[META_NULLED] as f64 / frames
        );
        for (n, heap) in HEAPS.read().unwrap_or_else(|e| e.into_inner()).iter().filter(|h| h.roomy()).enumerate() {
            tracing::info!("  native descriptors, view heap {n}: {} slots hold a record now", heap.metas());
        }
        // 12-20 (twins). Per heap with a region: the places in use now, the
        // most in use at once, and the slots that hold a buffer view with no
        // alternate view (a program that reads one reads null, so a draw that
        // would is not bound natively while any exists).
        let heaps = HEAPS.read().unwrap_or_else(|e| e.into_inner());
        for (n, heap) in heaps.iter().filter(|h| h.roomy()).enumerate() {
            let (lacking, (used, high, region)) = heap.twin_report();
            tracing::info!(
                "  native descriptors, alternate views of view heap {n}: {used} of {region} places in use, high-water {high}, \
                 {lacking} buffer-view slots without one"
            );
        }
    }
    // 12-20 (step 3). Why the slots above were left, and where the tables
    // in no heap of ours lie.
    let (fills, left, fits, spots) = COUNTS.take_more();
    let at = |s: Spot| spots[s as usize] as f64 / frames;
    if perf_enabled() {
        tracing::info!(
            "  native descriptors per frame, time on the title's threads (LARP_NATIVE_PERF): {}; slots a fill found made already {:.1}, \
             slots a copy found made already {:.1}, constant views rewritten identically {:.1}",
            timer_text(frames),
            at(Spot::FillSkipped),
            at(Spot::CopySkipped),
            at(Spot::ViewSkipped)
        );
    }
    // 12-20 (viewcache). Next to the lines above: what the cache found and made.
    if let Some(text) = viewcache_text(frames) {
        tracing::info!("  native descriptors, view cache (LARP_NATIVE_VIEWCACHE): {text}");
    }
    tracing::info!("  native descriptors per frame, table-fill slots left, by view and reason: {}", left_text(&fills, frames));
    tracing::info!(
        "  native descriptors per frame, copied slots left, by the source's view and reason: {}; apart from those, {:.1} had a destination in no heap, \
         {:.1} a destination past the host heap's slots, {:.1} a source in no heap, {:.1} a source the title never wrote",
        left_text(&left, frames),
        at(Spot::CopyDstOut),
        at(Spot::CopyDstPast),
        at(Spot::CopySrcOut),
        at(Spot::CopySrcUnwritten)
    );
    tracing::info!(
        "  native descriptors per frame, tables filled in no heap of ours (slots in them): {:.1} ({:.1}) in the transient pool, {:.1} ({:.1}) in a title heap \
         past the host heap's slots, {:.1} ({:.1}) in native memory that is not the pool, {:.1} ({:.1}) elsewhere; {:.1} fills with a layout that could not be read; \
         {:.1} fill slots that were zeros (null, not left)",
        at(Spot::PoolTables),
        at(Spot::PoolSlots),
        at(Spot::PastTables),
        at(Spot::PastSlots),
        at(Spot::ExtentTables),
        at(Spot::ExtentSlots),
        at(Spot::OtherTables),
        at(Spot::OtherSlots),
        at(Spot::FillNoLayout),
        at(Spot::FillNull)
    );
    tracing::info!(
        "  native descriptors per frame, views of no resource made as native null slots (not holes): {:.1}",
        at(Spot::NullMade)
    );
    if pool_enabled() {
        tracing::info!(
            "  native descriptors per frame, tables filled in the pool's native slots (LARP_NATIVE_POOLTABLES): {:.1} tables, {:.1} slots made natively \
             ({:.1} of them replacing a slot of an earlier fill), {:.1} slots left to the old path",
            at(Spot::PoolFilled),
            at(Spot::PoolMade),
            at(Spot::PoolReplaced),
            at(Spot::PoolLeft)
        );
        // 12-20 (ring). Per heap that takes the pool: what the draws copied into
        // the ring, the binds that found the copy made already, those that found
        // no room, and the ring's use now and its high-water since the last line.
        if batch_enabled() {
            batch::report(frames);
        }
        let heaps = HEAPS.read().unwrap_or_else(|e| e.into_inner());
        for heap in heaps.iter().filter(|h| h.ring.size() > 0) {
            if let Some(cache) = &heap.tables {
                cache.report(frames);
            }
            let r = heap.ring_report();
            if fillring_enabled() {
                tracing::info!(
                    "native direct ring fills per frame: {:.1} tables ({:.1} slots), {:.1} full at fill time",
                    r.filled as f64 / frames, r.filled_slots as f64 / frames, r.fill_full as f64 / frames
                );
            }
            tracing::info!(
                "  native descriptors per frame, the pool's descriptor ring: {:.1} tables copied ({:.1} slots), {:.1} binds that found the table copied this frame, \
                 {:.1} binds with no room in the ring (left to the old path), {:.1} slots skipped at the ring's end; in use now {} of {} slots, high-water {}",
                r.tables as f64 / frames,
                r.slots as f64 / frames,
                r.hits as f64 / frames,
                r.full as f64 / frames,
                r.skipped as f64 / frames,
                r.used,
                r.size,
                r.high
            );
        }
        if unbound_enabled() {
            tracing::info!(
                "  native descriptors per frame, twins copied into the ring's twin region with the tables: {:.1}",
                RING_TWINS.swap(0, Relaxed) as f64 / frames
            );
        }
        // 12-20 (rawbuf). The buffer views made raw this period, by kind.
        if let Some(text) = raw_made_text(frames) {
            tracing::info!("{text}");
        }
    }
    let causes: Vec<String> = fits
        .iter()
        .enumerate()
        .filter(|&(_, &n)| n != 0)
        .map(|(f, &n)| format!("{:.1} {}", n as f64 / frames, FIT_NAMES[f]))
        .collect();
    if !causes.is_empty() {
        tracing::info!("  native descriptors per frame, buffer views the host takes in another shape, by cause: {}", causes.join(", "));
    }
}

/// What a native slot was made from, to make it again where a copy cannot be
/// the card's (a source in a shader-visible heap, or overlapping ranges).
#[derive(Clone)]
pub(crate) enum What {
    Shader(View),
    Unordered(View),
    Rtv(RtvRecord),
    Dsv(RtvRecord),
    /// A constant buffer view, or a shader or unordered view of a buffer:
    /// made on a native extent, looked up again each time it is made.
    Buffer(View),
    /// A sampler or console sampler.
    Sampler(View),
    /// 12-20 (nulls). A shader view (`unordered` false) or an unordered view
    /// the title wrote with no resource: a null view on the console, so a real
    /// null descriptor of the view's kind here (of the title's own shape, if
    /// its description names one), made as any slot, not a hole.
    Null { unordered: bool, desc: Option<[u32; 10]> },
}

/// A slot: the key of the record it was made for, what it was made from, and
/// the host texture it shows, held while the slot is.
#[derive(Clone)]
struct Slot<R> {
    key: u64,
    what: What,
    // 12-20. A CPU heap has no shift table. Keep this word for a
    // descriptor copy into a visible heap. Zero for ordinary slots.
    cbv_word: u32,
    #[allow(dead_code)] // held, never read: the texture lives as long as the slot
    keep: Option<R>,
}

// 12-20 (perf2). 1,024 shards (was 64) and a cheap hasher: a CPU profile (h138, scene)
// put 9.6% of the title threads' on-CPU time in waits on these locks (`get`), and 8.7%
// more under the draw's table check, which asks them slot by slot.
// 12-20 (perf3). The slots of the heap's own range are in chunks of `CHUNK`
// consecutive slots, each its own lock and a plain array (no hashing, a table's
// slots under one lock); slots past the range go to `SHARDS` hashed shards.
const SHARDS: usize = 64;
const CHUNK: u32 = 64;

/// One lock's slots: `CHUNK` consecutive ones from `base` in an array (made at
/// the first write), and any others (past the heap's range) by index.
pub(crate) struct SlotMap<R> {
    base: u32,
    dense: bool,
    cells: Vec<Option<Entry<R>>>,
    other: HashMap<u32, Entry<R>, crate::host::FastHash>,
}

impl<R> SlotMap<R> {
    fn new(base: u32, dense: bool) -> Self {
        Self { base, dense, cells: Vec::new(), other: HashMap::default() }
    }

    fn cell(&self, index: u32) -> Option<usize> {
        let off = index.wrapping_sub(self.base);
        (self.dense && index >= self.base && off < CHUNK).then_some(off as usize)
    }

    fn get(&self, index: &u32) -> Option<&Entry<R>> {
        match self.cell(*index) {
            Some(at) => self.cells.get(at).and_then(Option::as_ref),
            None => self.other.get(index),
        }
    }

    fn get_mut(&mut self, index: &u32) -> Option<&mut Entry<R>> {
        match self.cell(*index) {
            Some(at) => self.cells.get_mut(at).and_then(Option::as_mut),
            None => self.other.get_mut(index),
        }
    }

    fn insert(&mut self, index: u32, entry: Entry<R>) -> Option<Entry<R>> {
        match self.cell(index) {
            Some(at) => {
                if self.cells.is_empty() {
                    self.cells.resize_with(CHUNK as usize, || None);
                }
                self.cells[at].replace(entry)
            }
            None => self.other.insert(index, entry),
        }
    }

    fn remove(&mut self, index: &u32) -> Option<Entry<R>> {
        match self.cell(*index) {
            Some(at) => self.cells.get_mut(at).and_then(Option::take),
            None => self.other.remove(index),
        }
    }

    fn contains_key(&self, index: &u32) -> bool {
        self.get(index).is_some()
    }
}

/// The native slots of one heap, by index, in chunks and shards so the threads
/// that write views do not meet on one lock. A slot with no entry is not native.
pub(crate) struct Slots<R> {
    /// A slot that is a `Hole` is one the title wrote a view into that this
    /// left to the old path (its host descriptor is null); the number says
    /// why ([`hole_code`]).
    /// 12-20 (perf3). The chunks of `[first, first + CHUNK * chunks)`.
    chunks: Vec<Mutex<SlotMap<R>>>,
    /// 12-20 (perf4). Each chunk's change count: bumped after any change to one of
    /// its slots (Release), read before a table's slots are judged (Acquire).
    gens: Vec<AtomicU32>,
    first: u32,
    shards: Vec<Mutex<SlotMap<R>>>,
    holes: AtomicU32,
}

#[derive(Clone)]
enum Entry<R> {
    Hole(u16),
    Made(Slot<R>),
}

impl<R: Clone> Slots<R> {
    fn new() -> Self {
        Self::range(0, 4096)
    }

    /// 12-20 (perf3). The slots of `[first, first + len)` in chunks of plain arrays;
    /// any other index in the hashed shards.
    fn range(first: u32, len: u32) -> Self {
        let chunks = len.div_ceil(CHUNK);
        Self {
            chunks: (0..chunks).map(|c| Mutex::new(SlotMap::new(first + c * CHUNK, true))).collect(),
            gens: (0..chunks).map(|_| AtomicU32::new(0)).collect(),
            first,
            shards: (0..SHARDS).map(|_| Mutex::new(SlotMap::new(0, false))).collect(),
            holes: AtomicU32::new(0),
        }
    }

    fn shard(&self, index: u32) -> std::sync::MutexGuard<'_, SlotMap<R>> {
        let lock = match index.checked_sub(self.first).map(|off| (off / CHUNK) as usize) {
            Some(chunk) if chunk < self.chunks.len() => &self.chunks[chunk],
            _ => &self.shards[index as usize % SHARDS],
        };
        lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 12-20 (perf4). The slot `index` changed: its chunk's count moves on (after
    /// the change, so a judge that read the count before it judges again).
    fn bump(&self, index: u32) {
        if let Some(count) = index.checked_sub(self.first).and_then(|off| self.gens.get((off / CHUNK) as usize)) {
            count.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    /// 12-20 (perf4). A number that changes whenever any slot of `[first, first +
    /// count)` does: the change counts of the chunks over it, mixed. None for a
    /// span not wholly in the chunks (or empty).
    fn span_signature(&self, first: u32, count: u32) -> Option<u64> {
        let from = first.checked_sub(self.first)? / CHUNK;
        let to = first.checked_add(count.checked_sub(1)?)?.checked_sub(self.first)? / CHUNK;
        let gens = self.gens.get(from as usize..=to as usize)?;
        let mut sig = 0xcbf2_9ce4_8422_2325u64 ^ u64::from(first) ^ (u64::from(count) << 32);
        for g in gens {
            sig = (sig ^ u64::from(g.load(std::sync::atomic::Ordering::Acquire))).wrapping_mul(0x0100_0000_01b3);
        }
        Some(sig)
    }

    /// Makes the slot `index` native, replacing what it held.
    fn put(&self, index: u32, slot: Slot<R>) {
        if let Some(Entry::Hole(_)) = self.shard(index).insert(index, Entry::Made(slot)) {
            self.holes.fetch_sub(1, Relaxed);
        }
        self.bump(index);
    }

    /// Marks the slot `index` as not native. True if it was.
    fn clear(&self, index: u32) -> bool {
        let was = self.shard(index).remove(&index);
        self.bump(index);
        match was {
            Some(Entry::Made(_)) => true,
            Some(Entry::Hole(_)) => {
                self.holes.fetch_sub(1, Relaxed);
                false
            }
            None => false,
        }
    }

    /// Notes that the title wrote a view into the slot `index` that is not
    /// native, for the reason `code` ([`hole_code`]).
    fn leave(&self, index: u32, code: u16) {
        if !matches!(self.shard(index).insert(index, Entry::Hole(code)), Some(Entry::Hole(_))) {
            self.holes.fetch_add(1, Relaxed);
        }
        self.bump(index);
    }

    fn get(&self, index: u32) -> Option<Slot<R>> {
        match self.shard(index).get(&index) {
            Some(Entry::Made(slot)) => Some(slot.clone()),
            _ => None,
        }
    }

    /// 12-20 (perf2). The record key of the view made at `index`, if one is:
    /// what the draw's table check compares, without cloning the slot (whose
    /// held texture is reference-counted, shared by the threads that draw).
    fn made_key(&self, index: u32) -> Option<u64> {
        match self.shard(index).get(&index) {
            Some(Entry::Made(slot)) => Some(slot.key),
            _ => None,
        }
    }

    /// The reason of the hole at the slot `index`, if it is one.
    fn hole(&self, index: u32) -> Option<u16> {
        match self.shard(index).get(&index) {
            Some(&Entry::Hole(code)) => Some(code),
            _ => None,
        }
    }

    /// Whether the slot `index` is native now.
    fn has(&self, index: u32) -> bool {
        matches!(self.shard(index).get(&index), Some(Entry::Made(_)))
    }

    /// 12-20 (perf). Whether the slot `index` is native and was made for the
    /// record `key` (a view's generation and entry): its descriptor and words
    /// are those of that view already. A texture the title placed is never
    /// judged so: the registry it follows changes without a new record.
    fn made_for(&self, index: u32, key: u64) -> bool {
        matches!(self.shard(index).get(&index), Some(Entry::Made(slot)) if slot.key == key && !matches!(slot.what, What::Shader(View::Placed(..))))
    }

    /// 12-20 (perf). Whether the slot `index` has no entry (never written, or
    /// made empty): clearing it again changes nothing.
    fn is_vacant(&self, index: u32) -> bool {
        !self.shard(index).contains_key(&index)
    }

    /// 12-20 (perf). If the slot `index` holds the constant view of `address`
    /// and `size` already, it is now the slot of the record `key` (the title
    /// wrote the same view again): its descriptor stays. The raw constant's
    /// word it holds is returned.
    fn reuse_constant(&self, index: u32, key: u64, address: u64, size: u32) -> Option<u32> {
        let word = {
            let mut shard = self.shard(index);
            match shard.get_mut(&index) {
                Some(Entry::Made(slot)) if matches!(slot.what, What::Buffer(View::Constant(a, s)) if a == address && s == size) => {
                    slot.key = key;
                    Some(slot.cbv_word)
                }
                _ => None,
            }
        };
        // 12-20 (perf4). Its record key changed: a judged table over it is judged again.
        if word.is_some() {
            self.bump(index);
        }
        word
    }

    /// Whether the slot `index` is a hole.
    #[cfg(test)]
    fn is_left(&self, index: u32) -> bool {
        self.hole(index).is_some()
    }

    /// How many slots are holes.
    fn holes(&self) -> u32 {
        self.holes.load(Relaxed)
    }
}

/// 12-20 (twins). The place marker of a slot that holds a buffer view and
/// has no alternate view (the region is full, or the host could not make it).
const NO_TWIN: u32 = u32::MAX;

/// 12-20 (twins). The state of the alternate (raw) views of one heap: which
/// place of the compact region each title slot owns. Only a slot that holds
/// a buffer view gets one; the place goes back to the free list when the slot
/// stops holding one. A place is a "field" from 1 to `region`: the twin lives
/// at host slot `span + field`, and field 0 is the null slot before the
/// region, so a slot without one reads null.
struct TwinState {
    /// By title slot: 0 nothing, [`NO_TWIN`] a buffer view with no twin,
    /// else the field.
    owner: Vec<u32>,
    free: Vec<u32>,
    /// The fields handed out so far for the first time (the next is `next + 1`).
    next: u32,
    used: u32,
    high: u32,
    lacking: u32,
    /// 12-20 (grid). The slots marked [`NO_TWIN`], so a count of them over a
    /// whole heap can say what kind of view the first one holds.
    lacks: std::collections::BTreeSet<u32>,
}

struct Twins {
    region: u32,
    state: Mutex<TwinState>,
    /// 12-20 (perf6). `owner` as it stands, readable without the lock: written
    /// under it after each change, so a slot that owns nothing (most: only typed
    /// buffer views have twins) is cleared without taking the lock (~200k slot
    /// makes a frame on five threads took it).
    mirror: Vec<std::sync::atomic::AtomicU32>,
}

impl Twins {
    /// `slots` title slots (all that the host heap holds; the pool's staged
    /// slots do not take places here, they have their own twins, 12-20
    /// ringtwins) that share `region` places; none of either for a heap with no
    /// region.
    fn new(slots: u32, region: u32) -> Self {
        let slots = if region == 0 { 0 } else { slots as usize };
        let state = TwinState { owner: vec![0; slots], free: Vec::new(), next: 0, used: 0, high: 0, lacking: 0, lacks: Default::default() };
        let mirror = (0..slots).map(|_| std::sync::atomic::AtomicU32::new(0)).collect();
        Self { region, state: Mutex::new(state), mirror }
    }

    /// 12-20 (perf6). Slot `index`'s owner word is now `value` (called under the lock).
    fn mirrored(&self, index: u32, value: u32) {
        if let Some(m) = self.mirror.get(index as usize) {
            m.store(value, std::sync::atomic::Ordering::Release);
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, TwinState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The place of slot `index`'s twin, 0 if it has none.
    #[cfg(test)]
    fn field(&self, index: u32) -> u32 {
        self.state().owner.get(index as usize).copied().filter(|&f| f != NO_TWIN).unwrap_or(0)
    }

    /// Whether `give` would find a place for slot `index` now.
    fn can_give(&self, index: u32) -> bool {
        let s = self.state();
        match s.owner.get(index as usize) {
            None => false,
            Some(&f) if f != 0 && f != NO_TWIN => true,
            Some(_) => !s.free.is_empty() || s.next < self.region,
        }
    }

    /// The place of slot `index`'s twin (the one it has, else a new one).
    /// None, with the slot marked [`NO_TWIN`], when the region is full; None
    /// and no mark for a slot the heap does not hold.
    fn give(&self, index: u32) -> Option<u32> {
        let mut s = self.state();
        let old = *s.owner.get(index as usize)?;
        if old != 0 && old != NO_TWIN {
            return Some(old);
        }
        let field = match s.free.pop() {
            Some(f) => f,
            None if s.next < self.region => {
                s.next += 1;
                s.next
            }
            None => {
                if old == 0 {
                    s.lacking += 1;
                }
                s.owner[index as usize] = NO_TWIN;
                s.lacks.insert(index);
                self.mirrored(index, NO_TWIN);
                return None;
            }
        };
        if old == NO_TWIN {
            s.lacking -= 1;
            s.lacks.remove(&index);
        }
        s.owner[index as usize] = field;
        self.mirrored(index, field);
        s.used += 1;
        s.high = s.high.max(s.used);
        Some(field)
    }

    /// Slot `index` holds a buffer view whose twin could not be made: it has
    /// none (its place, if it had one, is free again). The place it gave up.
    fn lack(&self, index: u32) -> Option<u32> {
        let mut s = self.state();
        let old = *s.owner.get(index as usize)?;
        if old == NO_TWIN {
            return None;
        }
        s.owner[index as usize] = NO_TWIN;
        self.mirrored(index, NO_TWIN);
        s.lacking += 1;
        s.lacks.insert(index);
        (old != 0).then(|| {
            s.free.push(old);
            s.used -= 1;
            old
        })
    }

    /// Slot `index` holds no buffer view any more: it owns nothing. The place
    /// it gave up, if it had one.
    fn clear(&self, index: u32) -> Option<u32> {
        // 12-20 (perf6). Owning nothing (or not held): nothing to give up, no lock.
        if self.mirror.get(index as usize).is_none_or(|m| m.load(std::sync::atomic::Ordering::Acquire) == 0) {
            return None;
        }
        let mut s = self.state();
        let old = std::mem::take(s.owner.get_mut(index as usize)?);
        self.mirrored(index, 0);
        if old == NO_TWIN {
            s.lacking -= 1;
            s.lacks.remove(&index);
            return None;
        }
        (old != 0).then(|| {
            s.free.push(old);
            s.used -= 1;
            old
        })
    }

    /// Whether slot `index` holds a buffer view with no twin.
    fn is_lacking(&self, index: u32) -> bool {
        // 12-20 (perf6). From the mirror: no lock.
        self.mirror.get(index as usize).map(|m| m.load(std::sync::atomic::Ordering::Acquire)) == Some(NO_TWIN)
    }

    /// The first of `count` slots from `first` that lacks a twin, as its offset.
    fn first_lacking(&self, first: u32, count: u32) -> Option<u32> {
        let s = self.state();
        if s.lacking == 0 {
            return None;
        }
        (0..count).find(|&k| s.owner.get(first.saturating_add(k) as usize) == Some(&NO_TWIN))
    }

    /// 12-20 (grid). The first slot (by index) that holds a buffer view with no twin.
    fn first_lacking_slot(&self) -> Option<u32> {
        self.state().lacks.first().copied()
    }

    /// Slots that hold a buffer view with no twin.
    fn lacking(&self) -> u32 {
        self.state().lacking
    }

    /// Places in use now, the most in use at once, the places in all.
    fn use_of(&self) -> (u32, u32, u32) {
        let s = self.state();
        (s.used, s.high, self.region)
    }
}

/// 12-20 (step 3). The shifts of the alternate (raw) views: one dword for each
/// title slot and one more for the null slot, in an upload buffer the host
/// keeps mapped, and read by the native form through a raw view at the slot
/// after the last null one of the host view heap ([`NativeHeap::shift_slot`]).
/// Dword `i` is the bytes (0, 4, 8 or 12) by which the alternate view of
/// slot `i` begins before the title's view: D3D12 begins a raw view on 16
/// bytes, and a title's view may begin on any dword. The shader adds it to
/// every byte offset it reads through the alternate view of that slot.
///
/// 12-20 (twins). The dword also says where the slot's alternate view is:
/// bits 2..3 the shift, bits 4 and up the view's place in the compact region
/// ([`Twins`]), 0 for a slot with no alternate view. The dword after the
/// title's slots stays 0 (the shader's clamp lands on it).
/// 12-20. Bit zero marks a raw constant in the primary slot.
struct Shifts {
    /// Held so the mapping stays (none in a test, which maps memory of its own).
    _buffer: Option<ID3D12Resource>,
    data: *mut u32,
    len: u32,
    /// 12-20 (perf). The same `2 * len` dwords in plain memory (empty without
    /// the switch): a write that changes nothing is not made to the upload
    /// memory, which is slow to touch and slower to read.
    shadow: Vec<AtomicU32>,
}

// SAFETY: a mapped upload buffer written one dword at a time by the threads
// that make views, and read only by the card.
unsafe impl Send for Shifts {}
unsafe impl Sync for Shifts {}

impl Shifts {
    /// The table over `data` (`2 * len` dwords, all zero), with a shadow of it
    /// if `shadowed`.
    fn new(buffer: Option<ID3D12Resource>, data: *mut u32, len: u32, shadowed: bool) -> Self {
        let shadow: Vec<AtomicU32> = if shadowed { (0..2 * len).map(|_| AtomicU32::new(0)).collect() } else { Vec::new() };
        Self { _buffer: buffer, data, len, shadow }
    }

    /// Stores `word` at dword `at` of the shadow, if there is one: true if it
    /// held the word already (nothing to write).
    fn same_in_shadow(&self, at: u32, word: u32) -> bool {
        self.shadow.get(at as usize).is_some_and(|cell| cell.swap(word, Relaxed) == word)
    }

    fn set(&self, index: u32, shift: u32) {
        if index < self.len && !self.same_in_shadow(index, shift) {
            // SAFETY: inside the mapped buffer.
            unsafe { self.data.add(index as usize).write_volatile(shift) };
        }
    }

    /// 12-20 (perf). The words and records of the slots from `first`, written
    /// as two blocks (slots past the table are left out).
    fn set_run(&self, first: u32, words: &[u32], metas: &[u32]) {
        let n = words.len().min(metas.len()).min(self.len.saturating_sub(first) as usize);
        for k in 0..n {
            if let Some(cell) = self.shadow.get(first as usize + k) {
                cell.store(words[k], Relaxed);
            }
            if let Some(cell) = self.shadow.get((self.len + first) as usize + k) {
                cell.store(metas[k], Relaxed);
            }
        }
        // SAFETY: both blocks lie inside the mapped buffer of `2 * len` dwords
        // (`n` slots from `first`, which the clamp keeps inside), and the
        // slices are in plain memory, so they do not overlap it.
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr(), self.data.add(first as usize), n);
            std::ptr::copy_nonoverlapping(metas.as_ptr(), self.data.add((self.len + first) as usize), n);
        }
    }

    /// 12-20 (slotdump). The word and the record of slot `index`, as the card
    /// reads them (the shadow when there is one), for a diagnostic.
    fn peek(&self, index: u32) -> Option<(u32, u32)> {
        if index >= self.len {
            return None;
        }
        let read = |at: u32| {
            self.shadow.get(at as usize).map(|c| c.load(Relaxed)).unwrap_or_else(|| {
                // SAFETY: inside the mapped buffer of `2 * len` dwords.
                unsafe { self.data.add(at as usize).read_volatile() }
            })
        };
        Some((read(index), read(self.len + index)))
    }

    /// 12-20 (types). The record of slot `index` (what it holds, as the old
    /// table of strides says it: [`meta_word`]) is `word`; the one it had. The
    /// records follow the shifts in the same buffer, dword `len + index`.
    fn set_meta(&self, index: u32, word: u32) -> u32 {
        if index >= self.len {
            return 0;
        }
        // 12-20 (perf). The shadow knows the record it had and whether this changes it.
        if let Some(cell) = self.shadow.get((self.len + index) as usize) {
            let old = cell.swap(word, Relaxed);
            if old != word {
                // SAFETY: inside the mapped buffer, which holds `2 * len` dwords.
                unsafe { self.data.add((self.len + index) as usize).write_volatile(word) };
            }
            return old;
        }
        // SAFETY: inside the mapped buffer, which holds `2 * len` dwords.
        unsafe {
            let at = self.data.add((self.len + index) as usize);
            let old = at.read_volatile();
            at.write_volatile(word);
            old
        }
    }
}

/// 12-20 (types). What a title slot holds, as the one word a program that
/// reads the view's record from the heap at run time asks for: the element
/// stride in the low 30 bits, the integer and signed bits of a typed view's
/// format above them, or the constant-view marker on a Radeon, and 0 for any
/// slot that is not a buffer view (a texture, a target, a sampler, a slot with
/// nothing). The old path's table of strides holds the same word; this one is
/// written where the real descriptor is made.
fn meta_word(what: &What) -> u32 {
    match what {
        What::Buffer(view) | What::Shader(view) | What::Unordered(view) => super::host::stride_word(
            super::host::view_stride(view),
            super::host::view_kind(view),
            matches!(view, View::Constant(..)),
            larp_shader::emit::host_is_amd(),
        ),
        What::Rtv(_) | What::Dsv(_) | What::Sampler(_) | What::Null { .. } => 0,
    }
}

// 12-20. A heap-root read sees a buffer with 16-byte constant rows.
// The shift word directs its raw load to the primary slot.
fn slot_meta(what: &What, cbv_word: u32) -> u32 {
    if cbv_word & NATIVE_RAW_CBV != 0 { 16 } else { meta_word(what) }
}

/// The host side of a heap.
struct Side {
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    /// Only a heap with the alternate region has them.
    shifts: Option<Shifts>,
}

impl Side {
    fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + index as usize * self.step as usize }
    }
}

/// A title descriptor heap with the real host heap behind it.
pub(crate) struct NativeHeap {
    start: u64,
    kind: u32,
    /// The slots of the title's heap, of which the host holds the first `count`.
    title: u32,
    count: u32,
    visible: bool,
    /// Made when the first view is written: a host heap the size of the
    /// title's costs memory, and a title makes some it never writes.
    host: OnceLock<Option<Side>>,
    slots: Slots<ID3D12Resource>,
    /// 12-20 (step 4). With `LARP_NATIVE_UNBOUND` a shader-visible view heap
    /// is `count` slots, a null one, `alt` alternate views and a null one;
    /// a sampler heap says so for its clamp.
    unbound: bool,
    alt: u32,
    twins: Twins,
    /// 12-20 (rawbuf). Structured and raw buffer views are raw primaries here
    /// ([`rawbuf_enabled`]): the heap has no twin region and makes no twin.
    raw: bool,
    /// 12-20 (types). Slots that hold a record of what they hold now (not 0).
    with_meta: AtomicU32,
    /// 12-20 (pooltables, ring). The per-frame ring: host slots reserved after
    /// the title's `count` for copies of the transient pool's tables (a ring
    /// of no slots: this heap takes no pool). The pool's own slots are index
    /// `count + i` of the heap's index space, made in `staged`, and their
    /// native slots are `pooled`, apart from `slots` so the holes of the
    /// title's own slots stay what they were.
    ring: ring::Ring,
    /// Immutable blocks follow the ring in this same visible heap.
    tables: Option<tables::Cache>,
    staged: OnceLock<Option<Staged>>,
    pooled: Slots<ID3D12Resource>,
    /// 12-20 (retry). The title's own slots left for "buffer outside native
    /// memory" (their record is still in the heap), by index, with the address
    /// of the buffer the view names (0 until first needed). The pool's slots
    /// are not kept: each fill writes them again.
    left: Mutex<HashMap<u32, u64>>,
    /// 12-20 (perf7). One bit a title slot: set while it is in `left` (changed
    /// under its lock), so a store of a slot that is not kept skips the lock.
    left_bits: Vec<AtomicU64>,
    /// The frame of the last retry made for a draw ([`NativeHeap::retry_bind`]).
    retried: AtomicU64,
}

/// 12-20 (ring). The pool's descriptors: a CPU-only heap (no ceiling, never
/// bound) holding one slot for each slot of the pool, and what the ring needs
/// to know of them, each by the slot's place in the pool.
struct Staged {
    #[allow(dead_code)] // held, never read: `cpu` points into it
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    step: u32,
    slots: u32,
    /// As [`Shifts`] for the title's slots: the dword of each staged slot, which
    /// a copy into the ring writes to the ring slot's own dword.
    shifts: Vec<AtomicU32>,
    /// 12-20 (types). The same for the record of what each staged slot holds.
    metas: Vec<AtomicU32>,
    /// The stamp of the last write of each slot ([`STAMP`]): a table copied
    /// into the ring is current while none of its slots has a later stamp.
    stamps: Vec<AtomicU64>,
    /// A unique id for the last cached descriptor copied here. Zero is
    /// reserved for every other writer, including a cleared slot.
    view_ids: Vec<AtomicU64>,
    /// For a table the title's fill wrote at a slot, how many slots it has (0:
    /// not known), which a table read by a computed index copies.
    extents: Vec<AtomicU32>,
    /// 12-20 (ringtwins). The twins of the staged slots: a second CPU-only heap
    /// with a slot for each staged slot (a heap with no twin region has none).
    twins: Option<StagedTwins>,
    /// Staged slots that hold a buffer view and have no twin ([`STAGED_NONE`]).
    lacking: AtomicU32,
}

/// 12-20 (ringtwins). The staging heap of the twins.
struct StagedTwins {
    #[allow(dead_code)] // held, never read: `cpu` points into it
    heap: ID3D12DescriptorHeap,
    cpu: usize,
}

/// 12-20 (ring). The stamp of the latest write of a staged slot, as a number
/// that only goes up.
static STAMP: AtomicU64 = AtomicU64::new(0);

impl Staged {
    fn cpu(&self, place: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + place as usize * self.step as usize }
    }

    /// 12-20 (ringtwins). Where the twin of staged slot `place` is made, if
    /// there is a twin staging heap.
    fn twin_cpu(&self, place: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        let twins = self.twins.as_ref()?;
        Some(D3D12_CPU_DESCRIPTOR_HANDLE { ptr: twins.cpu + place as usize * self.step as usize })
    }

    /// 12-20 (ringtwins). The word of staged slot `place` is `word`, keeping the
    /// count of the slots that lack a twin.
    fn set_word(&self, place: u32, word: u32) {
        let Some(cell) = self.shifts.get(place as usize) else { return };
        count_lacking(&self.lacking, cell.swap(word, Relaxed), word);
    }

    /// Whether none of the `count` slots from `place` was written after `stamp`.
    fn unchanged(&self, place: u32, count: u32, stamp: u64) -> bool {
        unchanged_since(&self.stamps, place, count, stamp)
    }
}

/// 12-20 (ringtwins). The CPU-only heap for the twins of `slots` staged slots,
/// all null to begin with (a slot that has no twin is copied as null and no
/// descriptor is ever copied uninitialised). None if the host refuses it: the
/// pool's buffer views then have no twin, which a draw that needs one sees.
fn staging_twins(device: &ID3D12Device, slots: u32, step: u32) -> Option<StagedTwins> {
    // SAFETY: plain heap creation: a CPU-only heap is never bound.
    let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE(0),
            NumDescriptors: slots,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })
    };
    match made {
        Ok(heap) => {
            // SAFETY: a live heap.
            let cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart().ptr };
            for place in 0..slots {
                null_descriptor(device, 0, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + place as usize * step as usize });
            }
            COUNTS.copies[NULLED].fetch_add(u64::from(slots), Relaxed);
            tracing::info!(slots, "native descriptors: the staging heap of the pool's twins is made (CPU-only)");
            Some(StagedTwins { heap, cpu })
        }
        Err(e) => {
            tracing::warn!(error = %e, slots, "native descriptors: the staging heap of the pool's twins not made");
            None
        }
    }
}

/// 12-20 (ring). Whether none of the `count` stamps from `place` is later than
/// `stamp` (slots past the end are none).
fn unchanged_since(stamps: &[AtomicU64], place: u32, count: u32, stamp: u64) -> bool {
    let end = (place as usize).saturating_add(count as usize).min(stamps.len());
    stamps[(place as usize).min(end)..end].iter().all(|s| s.load(Relaxed) <= stamp)
}

impl NativeHeap {
    /// 12-20. Only heaps returned by binding reach the command list.
    pub(crate) fn descriptor_heap(&self) -> &ID3D12DescriptorHeap {
        &self.side().expect("a bound heap has a host side").heap
    }

    fn new(start: u64, kind: u32, count: u32, visible: bool, pool: u32) -> Self {
        Self::build_raw(start, kind, count, visible, unbound_enabled(), pool, rawbuf_enabled())
    }

    #[cfg(test)]
    fn build(start: u64, kind: u32, count: u32, visible: bool, unbound: bool) -> Self {
        Self::build_with(start, kind, count, visible, unbound, 0)
    }

    #[cfg(test)]
    fn build_with(start: u64, kind: u32, count: u32, visible: bool, unbound: bool, pool: u32) -> Self {
        Self::build_raw(start, kind, count, visible, unbound, pool, false)
    }

    fn build_raw(start: u64, kind: u32, count: u32, visible: bool, unbound: bool, pool: u32, raw: bool) -> Self {
        // (12-20, run nat106) A shader-visible host heap has a ceiling the
        // console's does not: the title's view heap has 1,245,184 slots and
        // CreateDescriptorHeap refused it (E_INVALIDARG), so nothing was
        // native. The host heap holds the title's first slots, 1:1, up to the
        // ceiling (1,000,000 views, D3D12's tier 2 maximum, which tier 3
        // cards meet; 2048 samplers); a slot past it is no slot of this heap
        // (`index`), left to the old path and counted as in no heap of ours.
        let raw_pool = pool != 0 && raw && unbound && visible && kind == 0;
        let cache = raw_pool && tablecache_enabled();
        let (pool, reserved) = pool_partition(pool, cache, raw_pool && fillring_enabled());
        let (held, alt) = shape_raw(kind, visible, count, unbound, reserved, raw);
        if count > held {
            tracing::info!(count, held, kind, "native descriptors: the host heap holds the title heap's first slots up to the host's ceiling");
        }
        if pool > 0 {
            tracing::info!(count, held, ring = pool, "native descriptors: the host heap also holds a ring for the transient pool's tables, after the title's slots");
        }
        Self {
            start,
            kind,
            title: count,
            count: held,
            visible,
            host: OnceLock::new(),
            // 12-20 (perf3). The title's slots the host holds, in chunks.
            slots: Slots::range(0, held),
            unbound,
            alt,
            twins: Twins::new(held, alt),
            // The raw form is for every view heap: a heap the title writes into and
            // the draws never bind makes the raw primaries its copies carry to the
            // bound heap (which holds the per-slot words).
            raw: raw && unbound && kind == 0,
            with_meta: AtomicU32::new(0),
            ring: ring::Ring::new(pool),
            tables: (cache || (raw_pool && fillring_enabled())).then(|| tables::Cache::new(pool, cache)),
            staged: OnceLock::new(),
            // 12-20 (perf3). The pool's slots (index `held + i`, up to the staging heap's
            // most), in chunks, for a heap that takes the pool.
            pooled: Slots::range(held, if pool > 0 { STAGING_MAX } else { 0 }),
            left: Mutex::new(HashMap::new()),
            left_bits: (0..held.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            retried: AtomicU64::new(u64::MAX),
        }
    }

    /// Whether the host heap has the null slot and the alternate region.
    fn roomy(&self) -> bool {
        self.unbound && self.visible && self.kind == 0
    }

    /// 12-20 (pooltables, ring). The slots before the null slot: the title's,
    /// then the ring's and any persistent blocks. This is the clamp of a
    /// computed index.
    fn span(&self) -> u32 {
        self.count + self.ring.size() + self.tables.as_ref().map_or(0, tables::Cache::size)
    }

    /// The slots of the host heap.
    fn total(&self) -> u32 {
        if self.roomy() { self.span() + 3 + self.room() } else { self.span().max(1) }
    }

    /// 12-20 (ringtwins). The places of the twin region in all: the main
    /// region's, then one for each ring slot (a ring copy's slot `r` has the
    /// place `alt + 1 + r`, [`Self::ring_field`]).
    fn room(&self) -> u32 {
        // 12-20 (rawbuf). The ring takes no twin places. (12-20, typedraw) The
        // main region holds the raw twins of typed buffer views only.
        if self.raw { self.alt } else { self.alt + self.ring.size() }
    }

    /// 12-20 (ringtwins). The field of the twin of ring slot `place`.
    fn ring_field(&self, place: u32) -> u32 {
        self.alt + 1 + place
    }

    /// 12-20 (step 3). The slot of the raw view of the shifts, after the
    /// alternate views and the null slot that ends them.
    fn shift_slot(&self) -> u32 {
        self.span() + 2 + self.room()
    }

    /// 12-20 (pooltables, ring). Where the pool's slots are now: the pool's
    /// first address and how many slots of it have a place here (the pool's
    /// size as the title told it, up to [`STAGING_MAX`], or the staging heap's
    /// size once it is made). None for a heap that takes no pool, before the
    /// pool is known, and for a pool not on 32 bytes.
    fn pool_window(&self) -> Option<(u64, u32)> {
        let (from, to) = crate::heapfeed::transient_range();
        self.window_in(from, to)
    }

    fn window_in(&self, from: u64, to: u64) -> Option<(u64, u32)> {
        if self.ring.size() == 0 {
            return None;
        }
        let step = u64::from(super::increment(self.kind)?);
        let slots = to.checked_sub(from)? / step;
        // The staging heap, once made, is the size the pool was then.
        let cap = self.staged.get().and_then(Option::as_ref).map_or(STAGING_MAX, |s| s.slots);
        (slots > 0 && from % step == 0).then(|| (from, slots.min(u64::from(cap)) as u32))
    }

    /// 12-20 (ring). The staging heap of the pool's slots, made when the pool
    /// is first known and the host has a device (tried again if it did not).
    fn staging(&self) -> Option<&Staged> {
        if let Some(staged) = self.staged.get() {
            return staged.as_ref();
        }
        let (_, slots) = self.pool_window()?;
        let host = host_device()?;
        self.staged
            .get_or_init(|| {
                // SAFETY: plain heap creation: a CPU-only heap is never bound, so it has
                // none of the shader-visible heap's ceiling.
                let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                    host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE(self.kind as i32),
                        NumDescriptors: slots,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                        NodeMask: 0,
                    })
                };
                match made {
                    Ok(heap) => {
                        // SAFETY: a live heap.
                        let (cpu, step) = unsafe {
                            (
                                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                                host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE(self.kind as i32)),
                            )
                        };
                        let zeros = |n: u32| (0..n).map(|_| AtomicU32::new(0)).collect::<Vec<_>>();
                        // 12-20 (ringtwins). The twins' own staging heap, where the
                        // heap has a twin region for the ring to copy them into.
                        // 12-20 (rawbuf). With raw primaries there are no twins to stage.
                        let twins = if self.roomy() && !self.raw { staging_twins(&host.device, slots, step) } else { None };
                        let staged = Staged {
                            twins,
                            lacking: AtomicU32::new(0),
                            heap,
                            cpu,
                            step,
                            slots,
                            shifts: zeros(slots),
                            metas: zeros(slots),
                            stamps: (0..slots).map(|_| AtomicU64::new(0)).collect(),
                            view_ids: if self.raw && batch_enabled() {
                                (0..slots).map(|_| AtomicU64::new(0)).collect()
                            } else {
                                Vec::new()
                            },
                            extents: zeros(slots),
                        };
                        // A slot the title never writes reads null, as in the main heap.
                        for place in 0..slots {
                            null_descriptor(&host.device, self.kind, staged.cpu(place));
                        }
                        COUNTS.copies[NULLED].fetch_add(u64::from(slots), Relaxed);
                        tracing::info!(slots, "native descriptors: the staging heap of the transient pool's tables is made (CPU-only, no ceiling)");
                        Some(staged)
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, slots, "native descriptors: the staging heap of the pool's tables not made");
                        None
                    }
                }
            })
            .as_ref()
    }

    /// 12-20 (ring). Where the descriptor of slot `index` is made: the host
    /// heap's own slot for a title slot, the staging heap's for the pool's.
    fn cpu_of(&self, side: &Side, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        if index < self.count {
            return Some(side.cpu(index));
        }
        let staged = self.staging()?;
        (index - self.count < staged.slots).then(|| staged.cpu(index - self.count))
    }

    /// 12-20 (ring). The dword of the shifts table for slot `index` is `dword`:
    /// in the table for a title slot, in the staged slot's own for the pool's.
    fn set_shift(&self, side: &Side, index: u32, dword: u32) {
        if index < self.count {
            if let Some(shifts) = &side.shifts {
                shifts.set(index, dword);
            }
        } else if let Some(staged) = self.staged.get().and_then(Option::as_ref) {
            // 12-20. Clearing a slot also clears any staged constant word.
            // 12-20 (rawbuf). A staged word keeps a title slot's dword (a remainder in
            // bits 2..3, a raw constant's tag in bit 0) above the low four bits, which
            // are [`STAGED_TWIN`] and [`STAGED_NONE`] ([`ring_word`], [`ring_word_raw`]).
            // Only 0 or such a dword comes here: a twin's staged word is set by
            // [`Self::pool_twin`], not through this.
            staged.set_word(index - self.count, dword << 4);
        }
    }

    /// 12-20 (types). The record of slot `index` is `word`, in the table for a
    /// title slot and in the staged slot's own for the pool's (a copy into the
    /// ring writes it to the ring slot's). Only a heap with the per-slot tables
    /// keeps them. Counts the slots that hold one.
    fn set_meta(&self, side: &Side, index: u32, word: u32) {
        let old = if index < self.count {
            let Some(shifts) = &side.shifts else { return };
            shifts.set_meta(index, word)
        } else if let Some(cell) = self.staged.get().and_then(Option::as_ref).and_then(|s| s.metas.get((index - self.count) as usize)) {
            cell.swap(word, Relaxed)
        } else {
            return;
        };
        self.note_meta(old, word);
    }

    /// 12-20 (types). A slot's record went from `old` to `word`: counted when
    /// the slot starts or stops holding one.
    fn note_meta(&self, old: u32, word: u32) {
        match (old != 0, word != 0) {
            (false, true) => {
                self.with_meta.fetch_add(1, Relaxed);
                COUNTS.copies[META_MADE].fetch_add(1, Relaxed);
            }
            (true, false) => {
                let _ = self.with_meta.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
                COUNTS.copies[META_NULLED].fetch_add(1, Relaxed);
            }
            _ => {}
        }
    }

    /// 12-20 (types). The slots that hold a record of what they hold now.
    fn metas(&self) -> u32 {
        self.with_meta.load(Relaxed)
    }

    /// 12-20 (ring). The pool's slot `index` was just written: a copy of its
    /// table in the ring is no longer current.
    fn touch(&self, index: u32) {
        if index >= self.count
            && let Some(staged) = self.staged.get().and_then(Option::as_ref)
            && let Some(stamp) = staged.stamps.get((index - self.count) as usize)
        {
            if let Some(id) = staged.view_ids.get((index - self.count) as usize) {
                id.store(0, Relaxed);
            }
            stamp.store(STAMP.fetch_add(1, Relaxed) + 1, Relaxed);
        }
    }

    /// 12-20 (ring). The table the title's fill wrote at pool slot `index` has
    /// `len` slots.
    fn note_extent(&self, index: u32, len: u32) {
        if index >= self.count
            && let Some(extent) = self.staging().and_then(|s| s.extents.get((index - self.count) as usize))
        {
            extent.store(len, Relaxed);
        }
    }

    /// 12-20 (ring). How many slots the table the title's fill wrote at pool
    /// slot `index` has (0 if it is not known).
    fn extent(&self, index: u32) -> u32 {
        self.staged
            .get()
            .and_then(Option::as_ref)
            .and_then(|s| s.extents.get(index.checked_sub(self.count)? as usize))
            .map_or(0, |e| e.load(Relaxed))
    }

    /// 12-20 (ring). The slots of the pool table of `count` slots at index
    /// `first`, copied into the ring for a draw recorded now (`CopyDescriptorsSimple`
    /// from the staging heap into the visible heap, at call time): the index of
    /// the copy in the host heap, and the lease the list must hold until it is
    /// reset. A table is copied once a frame while its slots are as they were.
    /// None when no room is left in the ring (counted), or the pool has no
    /// staging heap.
    fn ring_copy(&self, side: &Side, first: u32, count: u32) -> Option<(u32, Arc<ring::Lease>)> {
        let _timer = Timer::start(T_RING);
        let staged = self.staging()?;
        let place = first.checked_sub(self.count)?;
        let range = staged.shifts.get(place as usize..(place + count) as usize)?;
        let host = host_device()?;
        // Read before the copy: a slot written while it runs has a later stamp.
        let now = STAMP.load(Relaxed);
        let (at, lease) = self.ring.place(
            crate::frame::current(),
            first,
            count,
            now,
            |stamp| staged.unchanged(place, count, stamp),
            |at| {
                let to = self.count + at;
                // Unused positions can still contain a recycled descriptor
                // in staging. Never copy one to the visible heap.
                // SAFETY: Each run lies within the checked source range
                // and the new leased reservation, in separate live heaps.
                let copy = |offset, len| unsafe {
                    host.device.CopyDescriptorsSimple(
                        len,
                        side.cpu(to + offset),
                        staged.cpu(place + offset),
                        D3D12_DESCRIPTOR_HEAP_TYPE(self.kind as i32),
                    )
                };
                if native_cbv_root() {
                    material_runs(range, copy);
                } else {
                    copy(0, count);
                }
                // 12-20 (ringtwins). The table's twins go with it: each ring slot's dword
                // of the per-slot table names the twin place of that slot (one place for
                // each ring slot, in the ring's twin region), and the twins of the range
                // are copied there in one call. The shader finds a twin by the dword of
                // the slot it reads, as it does for a title slot.
                if let Some(shifts) = &side.shifts {
                    let mut twinned = 0u64;
                    // 12-20 (perf). The table's words and records are gathered and
                    // written in two blocks, not slot by slot.
                    let blocks = perf_enabled() || batch_enabled();
                    // The ordinary staged fallback still runs for dynamic
                    // tables. Keep a short table's two arrays on the stack.
                    let mut words = smallvec::SmallVec::<[u32; 64]>::new();
                    let mut records = smallvec::SmallVec::<[u32; 64]>::new();
                    if blocks {
                        words.reserve(count as usize);
                        records.reserve(count as usize);
                    }
                    for k in 0..count {
                        let staged_word = staged.shifts.get((place + k) as usize).map_or(0, |w| w.load(Relaxed));
                        twinned += u64::from(staged_word & STAGED_TWIN);
                        // 12-20 (rawbuf). With raw primaries the word is the remainder (and a
                        // raw constant's tag) alone: the primary range is copied above, and
                        // nothing else goes with it.
                        let word = if self.raw { ring_word_raw(staged_word) } else { ring_word(staged_word, self.ring_field(at + k)) };
                        // 12-20 (types). And the record of what the slot holds.
                        let meta = staged.metas.get((place + k) as usize).map_or(0, |w| w.load(Relaxed));
                        if blocks {
                            words.push(word);
                            records.push(meta);
                        } else {
                            shifts.set(to + k, word);
                            shifts.set_meta(to + k, meta);
                        }
                    }
                    if blocks {
                        shifts.set_run(to, &words, &records);
                    }
                    if twinned > 0
                        && let Some(from) = staged.twin_cpu(place)
                    {
                        // SAFETY: `count` slots in a row of the ring's twin region of the
                        // visible heap (one place for each ring slot, so it lies inside the
                        // heap), which no list in flight reads, from the twin staging heap's
                        // slots of the same table; both are live view heaps.
                        unsafe {
                            host.device.CopyDescriptorsSimple(
                                count,
                                self.twin_at(side, self.ring_field(at)),
                                from,
                                D3D12_DESCRIPTOR_HEAP_TYPE(self.kind as i32),
                            )
                        };
                        RING_TWINS.fetch_add(twinned, Relaxed);
                        RING_TWINS_ALL.fetch_add(twinned, Relaxed);
                    }
                }
            },
        )?;
        Some((self.count + at, lease))
    }

    /// 12-20 (ring). The ring's counts since the last report, and where it stands.
    fn ring_report(&self) -> ring::Report {
        self.ring.take_report()
    }

    /// 12-20 (ring). Makes the slot `index` native with `slot`, and says so
    /// to the ring.
    fn store(&self, index: u32, slot: Slot<ID3D12Resource>) {
        self.clear_mapping(index, 1);
        self.slots_of(index).put(index, slot);
        self.note_left(index, None);
        self.touch(index);
    }

    /// 12-20 (retry). Keeps the slot `index` for a retry if it is now a hole
    /// of the code `hole` and that is "buffer outside native memory" or (12-20,
    /// texretry) "no host texture yet"; else it is not kept (any more).
    fn note_left(&self, index: u32, hole: Option<u16>) {
        if index >= self.count || !retrying() {
            return;
        }
        let keep = matches!(hole, Some(code) if kept_why(hole_of(code).1));
        let (word, bit) = ((index / 64) as usize, 1u64 << (index % 64));
        // 12-20 (perf7). Not kept and not in the list: nothing to do, no lock.
        if !keep && self.left_bits.get(word).is_none_or(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit == 0) {
            return;
        }
        let mut left = self.left.lock().unwrap_or_else(|e| e.into_inner());
        // The key is looked up again at the next retry: it is of this
        // view, not of one the slot held before.
        if keep {
            left.insert(index, 0);
            if let Some(w) = self.left_bits.get(word) {
                w.fetch_or(bit, std::sync::atomic::Ordering::Release);
            }
        } else {
            left.remove(&index);
            if let Some(w) = self.left_bits.get(word) {
                w.fetch_and(!bit, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// 12-20 (retry). How many slots are kept for a retry.
    fn left_count(&self) -> usize {
        self.left.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 12-20 (retry). Makes again the kept slots `ask` names, from the title's
    /// record still in the heap: for [`Ask::Memory`] those left outside native
    /// memory whose view names an address in the ranges, for [`Ask::Textures`]
    /// those left with no host texture that name one of the textures, for
    /// [`Ask::Draw`] all that can have changed. Returns how many were made.
    fn retry(&self, ask: Ask) -> u32 {
        let kept: Vec<(u32, u64)> = self.left.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(&i, &a)| (i, a)).collect();
        let mut made = 0;
        for (index, known) in kept {
            let handle = self.handle(index);
            // Only a slot that is still the hole it was kept for.
            let held = self.slots.hole(index).map(|code| hole_of(code).1).filter(|&why| kept_why(why));
            let view = held.and_then(|_| super::view(handle));
            let (Some(held), Some(view)) = (held, view) else {
                self.note_left(index, None);
                continue;
            };
            // What the slot waits on: the buffer's address, or the texture.
            let key = if known != 0 {
                Some(known)
            } else if held == Why::Outside {
                view_base(&view)
            } else {
                texture_named(&view)
            };
            let Some(key) = key else {
                self.note_left(index, None);
                continue;
            };
            if known == 0 && let Some(entry) = self.left.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&index) {
                *entry = key;
            }
            let wanted = match (&ask, held) {
                (Ask::Memory(ranges), Why::Outside) => in_ranges(key, *ranges),
                (Ask::Textures(textures), Why::NoHostTexture) => textures.binary_search(&(key as usize)).is_ok(),
                (Ask::Draw, Why::Outside) => true,
                // A texture with no host copy still is not tried again: its slot would only fail the same way.
                (Ask::Draw, Why::NoHostTexture) => !crate::resource::host_waits(key as usize as This),
                _ => false,
            };
            if !wanted {
                continue;
            }
            RETRIED[held as usize].fetch_add(1, Relaxed);
            RETRY_ALL[ALL_TRIED[held as usize]].fetch_add(1, Relaxed);
            match slot_for(self, index, handle, &view) {
                // The title may have written the slot again while this was made.
                Ok(slot) if slot.key == record_key(handle) => {
                    self.store(index, slot);
                    RETRY_MADE[held as usize].fetch_add(1, Relaxed);
                    RETRY_ALL[ALL_MADE[held as usize]].fetch_add(1, Relaxed);
                    made += 1;
                }
                Ok(_) => {}
                Err(why) => {
                    RETRY_LEFT[why as usize].fetch_add(1, Relaxed);
                    // The same reason leaves it as it is (nothing to redo);
                    // another is its new reason.
                    if why != held {
                        self.drop_slot(index, Some(hole_code(kind_of(&view) as usize, why)));
                    }
                }
            }
        }
        made
    }

    /// 12-20 (retry). A draw met slot `index` (any slot: none) as a hole. Once
    /// a frame, retries every slot kept, first if the slot is one of them.
    /// True if that was done now (the caller asks the slot again).
    fn retry_bind(&self, index: Option<u32>) -> bool {
        if !retry_enabled() || self.left_count() == 0 {
            return false;
        }
        if index.is_some_and(|i| self.slots.hole(i).is_none_or(|code| !kept_why(hole_of(code).1))) {
            return false;
        }
        let frame = crate::frame::current();
        if self.retried.swap(frame, Relaxed) == frame {
            return false;
        }
        RETRY_PASSES[1].fetch_add(1, Relaxed);
        RETRY_ALL[1].fetch_add(1, Relaxed);
        self.retry(Ask::Draw);
        true
    }

    /// 12-20 (pooltables). The slots a table may lie in now: the title's and
    /// the pool window's.
    fn limit(&self) -> u32 {
        self.count + self.pool_window().map_or(0, |(_, slots)| slots)
    }

    /// 12-20 (pooltables). The native slots that hold slot `index`: the pool's
    /// from `count` up.
    fn slots_of(&self, index: u32) -> &Slots<ID3D12Resource> {
        if index >= self.count { &self.pooled } else { &self.slots }
    }

    fn clear_mapping(&self, first: u32, count: u32) {
        if let Some(cache) = &self.tables && first >= self.count {
            cache.clear(first - self.count, count);
        }
    }

    fn slot(&self, index: u32) -> Option<Slot<ID3D12Resource>> {
        if let Some(cache) = &self.tables && index >= self.count && index - self.count < STAGING_MAX
            && let Some(mut slot) = cache.slot(index - self.count)
        {
            // A mapping can outlive its visible space or a title resource.
            // For a CPU copy resolve its saved record again. In particular,
            // never follow a stale object pointer from a placed texture.
            let view = super::view_at(slot.key as u32, (slot.key >> 32) as u32)?;
            slot.what = resolve(&view).ok()?;
            return Some(slot);
        }
        self.slots_of(index).get(index)
    }

    /// 12-20 (step 4). A word of `USER_NATIVE_HEAP` for the native form's clamp:
    /// 0 the title slots of the view heap (the next slot is null), 1 how many
    /// of them have an alternate view, 2 the last slot of a sampler heap.
    pub(crate) fn heap_word(&self, dword: u32) -> Option<u32> {
        match dword {
            0 if self.roomy() => Some(self.span()),
            // 12-20 (ringtwins). The room of the whole twin region: the main
            // places and the ring's.
            1 if self.roomy() => Some(self.room()),
            2 if self.unbound && self.kind == 1 => Some(self.count.saturating_sub(1)),
            // 12-20 (types). The slot of the view of the per-slot tables.
            3 if self.roomy() => Some(self.shift_slot()),
            _ => None,
        }
    }

    /// 12-20 (twins). Where the alternate view with place `field` (1 up to
    /// `alt`) lives: after the null slot that follows the title's slots.
    fn twin_at(&self, side: &Side, field: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        side.cpu(self.span() + field)
    }

    /// 12-20 (twins). The slots of this heap that hold a buffer view and have
    /// no alternate view, and the places of the region in use, the most in
    /// use at once and in all.
    fn twin_report(&self) -> (u32, (u32, u32, u32)) {
        (self.twins.lacking(), self.twins.use_of())
    }

    /// 12-20 (twins). For a program that reads alternate views from the table
    /// at `first`: the offset of the first of its `count` slots that holds a
    /// buffer view with no alternate view, or (`count` None, a table read by a
    /// computed index) how many slots of the whole heap do, as the answer.
    ///
    /// 12-20 (ringtwins). A table in the pool's slots (`first` from `count`) is
    /// looked at in the staged words, which its ring copy carries to the ring
    /// ([`ring_word`]): the offset of its first lacking slot, over its `count`
    /// slots or (a computed index) over the slots the fill wrote it with. The
    /// slots of the title's heap that lack one are counted apart (the whole heap,
    /// for a heap root).
    fn twinless(&self, first: u32, count: Option<u32>) -> Option<u32> {
        // 12-20 (typedraw). With raw primaries the twins are only for typed buffer
        // views and are best effort: a slot without one has place 0, and the form
        // reads the slot itself, as before the twins were made (h138: 93% of draws
        // native). Refusing every draw whose table has a typed view without a twin
        // left 3% of draws native (h144: the region of 32,768 places runs full).
        if !self.roomy() || self.raw {
            return None;
        }
        let ring = first >= self.count;
        let found = if ring {
            let staged = self.staged.get().and_then(Option::as_ref)?;
            let len = count.unwrap_or_else(|| self.extent(first));
            staged_first_lacking(&staged.shifts, first - self.count, len)
        } else {
            match count {
                Some(count) => self.twins.first_lacking(first, count),
                None => Some(self.twins.lacking()).filter(|&n| n > 0),
            }
        };
        let offset = found?;
        // 12-20 (ringtwins). Which kind of view it is, for the split of the counts.
        // 12-20 (grid). A whole title heap says how many: the row is the first slot
        // that has none. (Before, it was "no view record", which read as slots the
        // title never wrote; every one counted holds a buffer view.)
        let row = if count.is_none() && !ring {
            self.twins.first_lacking_slot().and_then(|s| self.slots.get(s)).map_or(NO_RECORD, |s| row_of(&s.what))
        } else {
            let at = first + offset;
            self.slots_of(at).get(at).map_or(NO_RECORD, |s| row_of(&s.what))
        };
        note_twin(ring, row);
        Some(offset)
    }

    /// 12-20 (ringtwins). The pool slots that hold a buffer view with no twin,
    /// and the ring's use now, its high-water in all and its size (the twin
    /// region has one place for each ring slot, so these bound its places).
    fn ring_twin_report(&self) -> (u32, (u32, u32, u32)) {
        let lacking = self.staged.get().and_then(Option::as_ref).map_or(0, |s| s.lacking.load(Relaxed));
        (lacking, self.ring.standing())
    }

    /// 12-20 (n5e). For a draw that reads this whole heap through a heap root:
    /// how many of its slots hold a buffer view with no alternate view, None
    /// when there are none.
    pub(crate) fn twinless_whole(&self) -> Option<u32> {
        self.twinless(0, None)
    }

    /// The descriptor index of `handle`, if it lies in this heap: in the
    /// title's slots, or (pooltables) in the pool's window, where the pool's
    /// slot `i` is index `count + i`.
    fn index(&self, handle: u64) -> Option<u32> {
        self.index_in(handle, self.pool_window())
    }

    fn index_in(&self, handle: u64, window: Option<(u64, u32)>) -> Option<u32> {
        let step = u64::from(super::increment(self.kind)?);
        let own = handle.checked_sub(self.start).map(|d| d / step).filter(|&i| i < u64::from(self.count));
        if let Some(i) = own {
            return Some(i as u32);
        }
        let (from, slots) = window?;
        let i = handle.checked_sub(from)? / step;
        (i < u64::from(slots)).then(|| self.count + i as u32)
    }

    /// The title's handle of descriptor `index`.
    fn handle(&self, index: u32) -> u64 {
        self.handle_in(index, self.pool_window())
    }

    fn handle_in(&self, index: u32, window: Option<(u64, u32)>) -> u64 {
        let step = u64::from(super::increment(self.kind).unwrap_or(0));
        match window {
            Some((from, _)) if index >= self.count => from + u64::from(index - self.count) * step,
            _ => self.start + u64::from(index) * step,
        }
    }

    /// The host heap, made now if it is not. None if the host has no device
    /// yet (tried again later) or refused the heap (a view heap past the
    /// host's limit; not tried again).
    fn side(&self) -> Option<&Side> {
        if let Some(side) = self.host.get() {
            return side.as_ref();
        }
        let host = host_device()?;
        self.host
            .get_or_init(|| {
                let ty = D3D12_DESCRIPTOR_HEAP_TYPE(self.kind as i32);
                let flags = if self.visible {
                    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
                } else {
                    D3D12_DESCRIPTOR_HEAP_FLAG_NONE
                };
                // SAFETY: plain heap creation.
                let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                    host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: ty,
                        NumDescriptors: self.total(),
                        Flags: flags,
                        NodeMask: 0,
                    })
                };
                match made {
                    Ok(heap) => {
                        // SAFETY: a live heap; a GPU handle only of a visible one.
                        let (cpu, gpu, step) = unsafe {
                            (
                                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                                if self.visible { heap.GetGPUDescriptorHandleForHeapStart().ptr } else { 0 },
                                host.device.GetDescriptorHandleIncrementSize(ty),
                            )
                        };
                        let mut side = Side { heap, cpu, gpu, step, shifts: None };
                        // A slot the title never writes reads null, as on
                        // the console, not whatever the heap's memory held.
                        // (Also the null slots and the alternate region.)
                        for index in 0..self.total() {
                            null_descriptor(&host.device, self.kind, side.cpu(index));
                        }
                        COUNTS.copies[NULLED].fetch_add(u64::from(self.total()), Relaxed);
                        // 12-20 (step 3). The shifts of the alternate views, all
                        // zero, with a raw view of them in the heap's last slot.
                        if self.roomy() {
                            let len = self.span() + 1;
                            let slot = side.cpu(self.shift_slot());
                            // 12-20 (types). The records of what each slot holds
                            // follow the shifts in the same buffer, and its view.
                            side.shifts = host.upload_buffer(Pool::Bind, u64::from(len) * 8).map(|(buffer, data)| {
                                // SAFETY: a mapped upload buffer of `2 * len` dwords.
                                unsafe { std::ptr::write_bytes(data, 0, len as usize * 8) };
                                let desc = raw_srv_desc(0, len * 2);
                                // SAFETY: a live buffer and the last slot of our heap.
                                unsafe { host.device.CreateShaderResourceView(&buffer, Some(&desc), slot) };
                                Shifts::new(Some(buffer), data.cast(), len, perf_enabled())
                            });
                        }
                        Some(side)
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, count = self.count, kind = self.kind, "native descriptors: host heap not made");
                        None
                    }
                }
            })
            .as_ref()
    }

    /// The slot `index` is not native any more. If it was, its real
    /// descriptor is replaced by a null one (an unwritten slot, on the
    /// console), not left as it was.
    ///
    /// 12-20 (step 4). `wrote`: the title wrote a view there (not a slot
    /// copied from one it never wrote), so the slot is a hole, counted for
    /// the draws that read a table without a span. Its alternate view goes
    /// null with it. 12-20 (step 3). `hole` is then the reason, as a number
    /// ([`hole_code`]).
    fn drop_slot(&self, index: u32, hole: Option<u16>) {
        self.clear_mapping(index, 1);
        let slots = self.slots_of(index);
        let was = slots.clear(index);
        if let Some(code) = hole {
            slots.leave(index, code);
        }
        self.note_left(index, hole);
        let (Some(Some(side)), Some(host)) = (self.host.get(), host_device()) else { return };
        if was && let Some(at) = self.cpu_of(side, index) {
            null_descriptor(&host.device, self.kind, at);
            COUNTS.copies[NULLED].fetch_add(1, Relaxed);
            DROPPED.fetch_add(1, Relaxed);
        }
        // 12-20 (twins). Its alternate view goes null, its place is free for
        // another slot, and its dword of the table says it has none.
        let _records = Timer::start(T_RECORD);
        self.set_shift(side, index, 0);
        // 12-20 (types). It holds nothing now: its record is 0, as an empty slot's.
        self.set_meta(side, index, 0);
        drop(_records);
        // 12-20 (ring). A copy of its table in the ring is out of date.
        self.touch(index);
        if let Some(field) = self.twins.clear(index) {
            null_descriptor(&host.device, 0, self.twin_at(side, field));
        }
    }

    /// 12-20 (step 4). The alternate view of the title's slot `index`, made
    /// where the slot's own view is: a raw view of what a buffer view shows.
    /// Any other slot has none (null, if it had one).
    ///
    /// 12-20 (twins). Only a slot that holds a buffer view (not a constant
    /// one) gets one, in the next free place of the compact region, and its
    /// dword of the table (shift and place) is written once the view is made.
    /// A buffer view that gets none (the region is full, or the host could not
    /// make it) is marked so ([`NO_TWIN`]), counted, and reads null.
    fn twin(&self, side: &Side, index: u32, what: &What, cbv_word: u32) {
        let (true, Some(host)) = (self.roomy(), host_device()) else { return };
        let buffer = matches!(what, What::Buffer(view) if !matches!(view, View::Constant(..)));
        // 12-20 (ringtwins). A pool slot's twin is made in the twin staging heap, at
        // the slot's own place: it takes nothing of the main region.
        if index >= self.count {
            self.pool_twin(index, what, buffer, cbv_word);
            return;
        }
        let set = |dword: u32| self.set_shift(side, index, dword);
        if !buffer {
            // 12-20. A raw constant uses its own slot. Release any old twin.
            set(cbv_word);
            if let Some(field) = self.twins.clear(index) {
                null_descriptor(&host.device, 0, self.twin_at(side, field));
            }
            return;
        }
        let What::Buffer(view) = what else { return };
        let Some(field) = self.twins.give(index) else {
            // The region is full (or the slot is no slot of the table).
            set(0);
            TWIN_FULL.fetch_add(1, Relaxed);
            COUNTS.copies[TWIN_LEFT].fetch_add(1, Relaxed);
            return;
        };
        let at = self.twin_at(side, field);
        match twin_made(view, at) {
            // 12-20 (step 3). The bytes by which it begins before the slot's
            // own view, for the shader to add, with the twin's place.
            Ok(shift) => {
                set(shift | (field << 4));
                COUNTS.copies[TWIN_MADE].fetch_add(1, Relaxed);
            }
            Err(_) => {
                set(0);
                if let Some(field) = self.twins.lack(index) {
                    null_descriptor(&host.device, 0, self.twin_at(side, field));
                }
                COUNTS.copies[TWIN_LEFT].fetch_add(1, Relaxed);
            }
        }
    }

    /// 12-20 (rawbuf). The per-slot word of slot `index`, made from `what`. With raw
    /// primaries it is the bytes a raw buffer view's primary begins early (`known`
    /// if the caller just made the view, else worked out again; 0 for any slot that
    /// is no raw buffer view) or, for a raw constant view, `cbv_word` (the tag
    /// and its shift): no twin. Else the twin and its word ([`Self::twin`]).
    fn word(&self, side: &Side, index: u32, what: &What, known: Option<u32>, cbv_word: u32) {
        if self.raw {
            // 12-20 (typedraw). A typed buffer view of a title slot keeps its own
            // descriptor and gets a raw twin beside it, its place in bits 4 and up
            // and its shift in bits 2 and 3, for a program that reads it as raw
            // bytes (the form reads the twin when the place is not 0).
            if index < self.count
                && let What::Buffer(view) = what
                && !matches!(view, View::Constant(..))
                && raw_kind(view).is_none()
            {
                self.twin(side, index, what, cbv_word);
                return;
            }
            // Any other slot has no twin: one it had (a typed view before) goes.
            if index < self.count
                && let Some(field) = self.twins.clear(index)
                && let Some(host) = host_device()
            {
                null_descriptor(&host.device, 0, self.twin_at(side, field));
            }
            // A slot is one kind or the other, so at most one of the two is not 0.
            self.set_shift(side, index, cbv_word | known.unwrap_or_else(|| raw_remainder(what)));
        } else {
            self.twin(side, index, what, cbv_word);
        }
    }

    /// 12-20 (ringtwins). The twin of pool slot `index`, made beside its view in the
    /// twin staging heap, and the slot's staged word: the shift and
    /// [`STAGED_TWIN`] when made, [`STAGED_NONE`] for a buffer view whose twin the
    /// host could not make (or that has no twin heap). 12-20. A raw
    /// constant keeps its word above those bits until the ring copy.
    fn pool_twin(&self, index: u32, what: &What, buffer: bool, cbv_word: u32) {
        let Some(staged) = self.staged.get().and_then(Option::as_ref) else { return };
        let place = index - self.count;
        let (true, What::Buffer(view)) = (buffer, what) else {
            staged.set_word(place, cbv_word << 4);
            return;
        };
        let Some(at) = staged.twin_cpu(place) else {
            staged.set_word(place, STAGED_NONE);
            COUNTS.copies[TWIN_LEFT].fetch_add(1, Relaxed);
            return;
        };
        match twin_made(view, at) {
            Ok(shift) => {
                staged.set_word(place, shift | STAGED_TWIN);
                COUNTS.copies[TWIN_MADE].fetch_add(1, Relaxed);
            }
            Err(_) => {
                staged.set_word(place, STAGED_NONE);
                COUNTS.copies[TWIN_LEFT].fetch_add(1, Relaxed);
            }
        }
    }

    /// 12-20 (ringtwins). Whether slot `index` could get a twin now: a title slot
    /// if a place is free, a pool slot if there is a twin staging heap.
    fn can_twin(&self, index: u32) -> bool {
        if index >= self.count {
            self.staged.get().and_then(Option::as_ref).is_some_and(|s| s.twins.is_some())
        } else {
            self.twins.can_give(index)
        }
    }

    /// 12-20 (grid). Whether a structured view that is off its element grid may
    /// be made as a raw view that begins on the 16 bytes at or below its first
    /// byte, with its remainder recorded: where the slot's twin can be made
    /// beside it (the native form reads the twin and adds the remainder, never
    /// the primary), and in a view heap the draws never bind (the title writes its
    /// views into those and copies them to the bound heap, which makes the twin
    /// again from the same view: before this, every such view was a hole there,
    /// and the hole came along with each copy).
    fn raw_primary_ok(&self, side: &Side, index: u32) -> bool {
        (side.shifts.is_some() && self.can_twin(index)) || (grid_enabled() && self.kind == 0 && !self.visible)
    }

    /// 12-20 (grid). Whether the descriptor a card copy put in title slot
    /// `index` of this heap, from the slot `what`, cannot stand: a buffer view
    /// that the source may have made as a raw primary, into a heap that has no
    /// twin for it (a bound heap with no twin region, or a twin place that was
    /// not found). The copy makes it again here, which judges it by this
    /// heap's own rules.
    fn primary_unsafe(&self, index: u32, what: &What) -> bool {
        // 12-20 (rawbuf). A raw primary stands in any heap: its remainder is the slot's word.
        if self.raw {
            return false;
        }
        let (true, true, true) = (grid_enabled(), index < self.count, matches!(what, What::Buffer(view) if !matches!(view, View::Constant(..))))
        else {
            return false;
        };
        if self.roomy() { self.twins.is_lacking(index) } else { self.visible && self.kind == 0 }
    }

    /// Makes the real descriptor at `index` of `what`, returning the host
    /// texture the slot must hold. 12-20. Also return its raw constant word.
    fn make(&self, index: u32, what: &What) -> Result<(Option<ID3D12Resource>, u32), Why> {
        // Each kind of descriptor belongs in one type of heap: the host's
        // calls are wrong for another.
        let wanted = match what {
            What::Shader(_) | What::Unordered(_) | What::Buffer(_) | What::Null { .. } => 0,
            What::Sampler(_) => 1,
            What::Rtv(_) => 2,
            What::Dsv(_) => 3,
        };
        if self.kind != wanted {
            return Err(Why::NoHeap);
        }
        // 12-20 (pooltables). In a heap with no alternate region the pool's
        // slots have no alternate view, which a program that reads a buffer
        // slot as raw bytes would need: left to the old path. (12-20, twins:
        // with the region, any slot of the heap gets a place in it as it needs.)
        if !self.roomy() && index >= self.count && matches!(what, What::Buffer(view) if !matches!(view, View::Constant(..))) {
            return Err(misfit(Fit::PoolTwin));
        }
        let side = self.side().ok_or(Why::NoHeap)?;
        // 12-20 (ring). A pool slot is made in the staging heap.
        let at = self.cpu_of(side, index).ok_or(Why::NoHeap)?;
        // Also applies to sparse, oversized and rejected batches, and
        // descriptors copied into the pool. Title heaps remain addressable
        // by whole-heap roots and must keep their actual descriptors.
        if index >= self.count && native_cbv_root() && matches!(what, What::Buffer(View::Constant(..))) {
            self.staging().ok_or(Why::NoHeap)?.set_word(index - self.count, STAGED_ROOT);
            self.set_meta(side, index, 0);
            return Ok((None, 0));
        }
        let raw_of = match what {
            What::Buffer(view) if self.raw => raw_kind(view),
            _ => None,
        };
        // 12-20 (viewcache). With the switch, a view made before is copied from the
        // cache heap and the one not seen before is made there first.
        if let Some(done) = self.make_cached(side, index, what, at, raw_of) {
            return done;
        }
        let building = Timer::start(T_VIEW);
        let made = self.create(side, index, what, raw_of, at);
        drop(building);
        // 12-20 (step 4). At the same moment, the alternate view beside it.
        if let Ok((_, cbv_word, remainder)) = &made {
            let _records = Timer::start(T_RECORD);
            self.word(side, index, what, *remainder, *cbv_word);
            // 12-20 (types). And the record of what the slot holds, for a
            // program that reads a view's type from the heap at run time.
            self.set_meta(side, index, slot_meta(what, *cbv_word));
        }
        made.map(|(keep, cbv_word, _)| (keep, cbv_word))
    }

    /// 12-20 (viewcache). The real descriptor of `what` made at `at`, as `make`
    /// has always made it: the host texture the slot must hold, the raw constant's
    /// word, and (12-20, rawbuf) the remainder of a raw primary.
    fn create(
        &self,
        side: &Side,
        index: u32,
        what: &What,
        raw_of: Option<usize>,
        at: D3D12_CPU_DESCRIPTOR_HANDLE,
    ) -> Result<(Option<ID3D12Resource>, u32, Option<u32>), Why> {
        let mut cbv_word = 0;
        // 12-20 (rawbuf). The remainder of a raw primary made below.
        let mut remainder = None;
        let made = match what {
            // 12-20. The primary slot holds either kind of constant view.
            // A CPU heap carries the word in Slot until the device copies it.
            What::Buffer(View::Constant(address, size)) => {
                let raw = native_raw_cbv() && (!self.visible || side.shifts.is_some());
                cbv_word = constant_view(*address, *size, at, raw)?;
                Ok(None)
            }
            // 12-20 (rawbuf). A structured or raw buffer view is a raw view of its bytes
            // from the 16 bytes at or below, whatever its grid: no twin, and the bytes it
            // begins early are the slot's word.
            What::Buffer(view) if raw_of.is_some() => raw_primary(view, at).map(|shift| {
                remainder = Some(shift);
                if let Some(kind) = raw_of {
                    RAW_MADE[kind].fetch_add(1, Relaxed);
                }
                None
            }),
            // 12-20 (step 3). A structured view off its element grid can be a
            // raw view (shifted) where its alternate view is made and has its
            // shift: a slot of a heap that has the table and a place left in
            // the alternate region (12-20, twins).
            What::Buffer(view) => buffer_view(view, at, self.raw_primary_ok(side, index)).map(|()| None),
            What::Sampler(view) => sampler(view, at).map(|()| None),
            What::Null { unordered, desc } => null_view(*unordered, desc.as_ref(), at).map(|()| {
                COUNTS.spot(Spot::NullMade, 1);
                None
            }),
            What::Shader(view) | What::Unordered(view) => match super::host::make(view, at) {
                Ok(Some((kept, _shift))) => Ok(kept),
                Ok(None) | Err(_) => Err(Why::Refused),
            },
            What::Rtv(r) => target(r, at, false),
            What::Dsv(r) => target(r, at, true),
        };
        made.map(|keep| (keep, cbv_word, remainder))
    }

    /// 12-20 (viewcache). What a view resolves to, for its key: the host
    /// resource's number and the other things that decide its descriptor, and the
    /// host texture the slot must hold. None for a view the cache does not take
    /// (a target, a placed texture, a counted unordered view,
    /// a depth texture's twin, a range outside native memory): `create` then
    /// makes it, and says why it cannot, as it always did.
    fn probe(&self, side: &Side, index: u32, what: &What, raw_of: Option<usize>) -> Option<Probe> {
        let heap = self.kind as u8;
        match what {
            What::Null { .. } => Some(Probe { key: ViewKey::null(heap), keep: None }),
            // A sampler's descriptor follows the render ratio (`mip_bias`).
            What::Sampler(view) => {
                Some(Probe { key: ViewKey::of(heap, 0, [0, u64::from(crate::mip_bias::scale_bits())], view)?, keep: None })
            }
            What::Shader(view @ View::Shader(resource, _)) => {
                let copy = crate::resource::host_existing(*resource as This)?;
                Some(Probe { key: ViewKey::of(heap, 0, [copy.serial, 0], view)?, keep: Some(copy.texture.clone()) })
            }
            What::Unordered(view @ View::Unordered(resource, _, _)) => {
                let this = *resource as This;
                // A depth texture's view is of its colour twin, which has no number here.
                if crate::resource::twin_resource(this).is_some() || crate::resource::twin_plane_resource(this).is_some() {
                    return None;
                }
                let copy = crate::resource::host_existing(this)?;
                Some(Probe { key: ViewKey::of(heap, 0, [copy.serial, 0], view)?, keep: Some(copy.texture.clone()) })
            }
            What::Buffer(view) => self.probe_buffer(side, index, view, raw_of),
            _ => None,
        }
    }

    /// 12-20 (viewcache). [`Self::probe`] of a buffer view: the number of the host
    /// copy its bytes lie in, and the address of the buffer it names (the title
    /// resource's own memory may change under the same view).
    fn probe_buffer(&self, side: &Side, index: u32, view: &View, raw_of: Option<usize>) -> Option<Probe> {
        let heap = self.kind as u8;
        match view {
            View::Constant(address, size) => {
                if *address == 0 || *size == 0 {
                    return None;
                }
                let raw = native_raw_cbv() && (!self.visible || side.shifts.is_some());
                let (copy, fits) = constant_copy(*address, *size, raw)?;
                constant_probe(heap, view, copy.id(), raw, fits)
            }
            // Only the fill switches enable the placed-buffer key. Re-resolving
            // the copy distinguishes a remap at the same title address.
            View::Placed(_, resource, _) if resource[0] != 1 => None,
            // A counter is a second buffer the view names: not cached.
            View::Unordered(_, counter, _) if *counter != 0 => None,
            _ => {
                let (_, base, first, count, element) = buffer_span(view).ok()?;
                let (copy, _) = in_extent(base, first, count, element).ok()?;
                let mut flags = 0;
                if raw_of.is_some() {
                    flags |= viewcache::FLAG_RAW_PRIMARY;
                } else if self.raw_primary_ok(side, index) {
                    flags |= viewcache::FLAG_FALLBACK;
                }
                let key = if batch_enabled() {
                    ViewKey::buffer(heap, flags, [copy.id(), base], view)?
                } else {
                    ViewKey::of(heap, flags, [copy.id(), base], view)?
                };
                Some(Probe { key, keep: None })
            }
        }
    }

    /// 12-20 (viewcache). The slot `index` made from the cache: the descriptor is
    /// copied from the cache heap (made there first if no slot needed it before),
    /// and the words and the record are the entry's. None where the cache does not
    /// take the view (the caller makes it as it always did); else what `make`
    /// answers.
    fn make_cached(
        &self,
        side: &Side,
        index: u32,
        what: &What,
        at: D3D12_CPU_DESCRIPTOR_HANDLE,
        raw_of: Option<usize>,
    ) -> Option<Result<(Option<ID3D12Resource>, u32), Why>> {
        let lane = lane(self.kind)?;
        let host = host_device()?;
        let probe = {
            let _keying = Timer::start(T_CACHE);
            self.probe(side, index, what, raw_of)?
        };
        let (words, keep) = if let Some(words) = lane.get(&host.device, &probe.key, at) {
            // A view of a texture whose residency is pending waits, as its making did.
            if let Some(texture) = &probe.keep {
                crate::residency::settle(texture);
            }
            // What making it counts.
            if let Some(kind) = raw_of {
                RAW_MADE[kind].fetch_add(1, Relaxed);
            }
            if matches!(what, What::Null { .. }) {
                COUNTS.spot(Spot::NullMade, 1);
            }
            (words, probe.keep)
        } else {
            let mut kept = None;
            let made = lane.add(
                &host.device,
                &probe.key,
                at,
                |cell| {
                    let _building = Timer::start(T_VIEW);
                    let (keep, cbv, remainder) = self.create(side, index, what, raw_of, cell)?;
                    kept = keep;
                    Ok(Words { cbv, rem: remainder.unwrap_or(0), meta: slot_meta(what, cbv) })
                },
                // The resource may have been replaced while the view was made: then
                // the descriptor is for a slot, not for the key.
                || self.probe(side, index, what, raw_of).is_some_and(|again| again.key == probe.key),
            )?;
            // A view the host cannot make is not kept, and says why as it always did.
            match made {
                Ok(words) => (words, kept),
                Err(why) => return Some(Err(why)),
            }
        };
        let _records = Timer::start(T_RECORD);
        self.word(side, index, what, Some(words.rem), words.cbv);
        self.set_meta(side, index, words.meta);
        Some(Ok((keep, words.cbv)))
    }
}

/// 12-20 (viewcache). What a view resolved to ([`NativeHeap::probe`]).
struct Probe {
    key: ViewKey,
    /// The host texture a slot of this view holds (None for any other view).
    keep: Option<ID3D12Resource>,
}

/// 12-20 (viewcache). What a cached entry holds besides its descriptor: the raw
/// constant's word, the remainder of a raw primary (or an alternate view's
/// shift), and the record of what a slot holds ([`slot_meta`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Words {
    cbv: u32,
    rem: u32,
    meta: u32,
}

/// 12-20 (viewcache). The cache heap of one descriptor heap type: CPU-only, never
/// bound, one cell for each entry the clock holds.
struct Lane {
    clock: Clock<ViewKey, Words>,
    #[allow(dead_code)] // held, never read: `cpu` points into it
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    step: usize,
    kind: u32,
}

/// 12-20 (viewcache). Shards of each lane, and cells: 262,144 view descriptors
/// and 2,048 sampler descriptors.
const CACHE_SHARDS: usize = 64;
// 12-20 (viewcache, placed buffers). 1,048,576 (was 262,144, full with ~1.4k evictions a frame before placed buffer views were taken): a CPU-only heap, 32 MB.
const CACHE_VIEW_CELLS: u32 = 1_048_576;
const CACHE_SAMPLER_CELLS: u32 = 2_048;

static LANES: [OnceLock<Option<Lane>>; 2] = [const { OnceLock::new() }; 2];

/// 12-20 (viewcache). The cache of heap type `kind` (views 0, samplers 1), made
/// when first asked with the host's device; None with the switch off, for a
/// render target or depth heap, and where the host refused the cache heap.
fn lane(kind: u32) -> Option<&'static Lane> {
    if kind > 1 || !viewcache_enabled() {
        return None;
    }
    let once = &LANES[kind as usize];
    if let Some(made) = once.get() {
        return made.as_ref();
    }
    let host = host_device()?;
    once.get_or_init(|| Lane::make(&host.device, kind)).as_ref()
}

impl Lane {
    fn make(device: &ID3D12Device, kind: u32) -> Option<Lane> {
        let cells = if kind == 0 { CACHE_VIEW_CELLS } else { CACHE_SAMPLER_CELLS };
        // SAFETY: plain heap creation: a CPU-only heap is never bound.
        let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE(kind as i32),
                NumDescriptors: cells,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
        };
        match made {
            Ok(heap) => {
                // SAFETY: a live heap.
                let (cpu, step) = unsafe {
                    (
                        heap.GetCPUDescriptorHandleForHeapStart().ptr,
                        device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE(kind as i32)) as usize,
                    )
                };
                tracing::info!(cells, kind, "native descriptors: the view cache's heap is made (CPU-only)");
                Some(Lane { clock: Clock::new(CACHE_SHARDS, cells / CACHE_SHARDS as u32), heap, cpu, step, kind })
            }
            Err(e) => {
                tracing::warn!(error = %e, cells, kind, "native descriptors: the view cache's heap not made, views are made as they were");
                None
            }
        }
    }

    fn cpu_of(&self, cell: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + cell as usize * self.step }
    }

    /// Copies the descriptor in cache cell `cell` to `at`.
    fn copy(&self, device: &ID3D12Device, cell: u32, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
        // SAFETY: the cell holds a descriptor made for it (a cell is read only after
        // its entry is published, or by the thread that made it), `at` is a slot of
        // a host heap of the same type, and the cache heap is never shader-visible.
        unsafe { device.CopyDescriptorsSimple(1, at, self.cpu_of(cell), D3D12_DESCRIPTOR_HEAP_TYPE(self.kind as i32)) };
    }

    /// The entry of `key`, copied to `at` while its shard is locked (so the clock
    /// cannot give its cell to another entry meanwhile).
    fn get(&self, device: &ID3D12Device, key: &ViewKey, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<Words> {
        let _copying = Timer::start(T_COPY);
        self.clock.lookup(key.hash64(), key, |cell, words| {
            self.copy(device, cell, at);
            *words
        })
    }

    /// Makes the entry of `key`: `create` makes its descriptor in a cell, which is
    /// copied to `at`, and the entry is kept if `still` says the key is still true
    /// (asked with the shard locked) and no other thread kept it first. None: the
    /// shard had no cell to give, and nothing was made.
    fn add(
        &self,
        device: &ID3D12Device,
        key: &ViewKey,
        at: D3D12_CPU_DESCRIPTOR_HANDLE,
        create: impl FnOnce(D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<Words, Why>,
        still: impl FnOnce() -> bool,
    ) -> Option<Result<Words, Why>> {
        let reserved = self.clock.reserve(key.hash64())?;
        let cell = self.clock.cell(reserved);
        match create(self.cpu_of(cell)) {
            Err(why) => {
                self.clock.abandon(reserved);
                Some(Err(why))
            }
            Ok(words) => {
                {
                    let _copying = Timer::start(T_COPY);
                    self.copy(device, cell, at);
                }
                self.clock.publish_if(reserved, key.clone(), words, still);
                Some(Ok(words))
            }
        }
    }
}

/// 12-20 (viewcache). The decodes of table entries' records, by record key
/// (generation above, entry below), for a table fill: reading one is a lookup in
/// one of 64 shards, not the lock of the title's whole view list.
///
/// Why the record key names the view: a record names a table entry `i` of the
/// title's view list by `i` and the entry's generation, and the list holds one
/// view for `i` until a release ends the entry, which gives `i` a new generation
/// at once (`Views::forget`, `Views::free_ownerless`: the generation changes
/// before the entry is free to hold another view). So (`i`, generation) is the
/// view for as long as the generation is the entry's own, and [`view_ended`] is
/// called when it stops being. Only such records are kept: a view a record holds
/// whole (a constant's, a placed one's) costs nothing to read.
static DECODED: OnceLock<Clock<u64, View>> = OnceLock::new();
const DECODE_CELLS: u32 = 8192;

fn decoded() -> Option<&'static Clock<u64, View>> {
    viewcache_enabled().then(|| DECODED.get_or_init(|| Clock::new(CACHE_SHARDS, DECODE_CELLS)))
}

/// 12-20 (viewcache). `super::view(handle)`, from the decode cache if it holds it.
fn decode(handle: u64) -> Option<View> {
    let Some(cache) = decoded() else { return super::view(handle) };
    if handle == 0 {
        return None;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG || generation >> super::KIND_SHIFT != 0 {
        return super::view(handle);
    }
    let key = u64::from(generation) << 32 | u64::from(i);
    let hash = viewcache::mix64(key);
    if let Some(view) = cache.lookup(hash, &key, |_, view| view.clone()) {
        return Some(view);
    }
    // Read for the very (entry, generation) the record named, not for whatever the
    // slot holds by now. A release that ends it after this read is seen by the count.
    let before = super::ended_count();
    let view = super::view_at(i, generation)?;
    if let Some(reserved) = cache.reserve(hash) {
        // Asked with the shard locked: the end of the entry (the count, then its
        // `view_ended`, which waits for this lock) cannot slip in between.
        cache.publish_if(reserved, key, view.clone(), || super::ended_count() == before);
    }
    Some(view)
}

/// 12-20 (viewcache). The title's view-list entry `i` of `generation` ended (a
/// release): its decode is dropped.
pub(super) fn view_ended(i: u32, generation: u32) {
    if let Some(cache) = DECODED.get() {
        let key = u64::from(generation) << 32 | u64::from(i);
        cache.remove(viewcache::mix64(key), &key);
    }
    tables::ended(i);
}

/// 12-20 (viewcache). The cache's line, with the other native descriptor lines:
/// hits, misses, evictions and entries of the view cache by heap type, and the
/// decode cache's. None with the switch off.
fn viewcache_text(frames: f64) -> Option<String> {
    if !viewcache_enabled() {
        return None;
    }
    let mut parts = Vec::new();
    for (name, once) in ["view", "sampler"].iter().zip(&LANES) {
        if let Some(Some(lane)) = once.get() {
            let (hits, misses, evictions) = lane.clock.take_counts();
            parts.push(format!(
                "{name} descriptors: {:.1} hits, {:.1} misses, {:.1} evictions a frame, {} of {} entries",
                hits as f64 / frames,
                misses as f64 / frames,
                evictions as f64 / frames,
                lane.clock.len(),
                lane.clock.cells()
            ));
        }
    }
    if let Some(cache) = DECODED.get() {
        let (hits, misses, evictions) = cache.take_counts();
        parts.push(format!(
            "decodes of table entries: {:.1} hits, {:.1} misses, {:.1} evictions a frame, {} of {} entries",
            hits as f64 / frames,
            misses as f64 / frames,
            evictions as f64 / frames,
            cache.len(),
            cache.cells()
        ));
    }
    Some(parts.join("; "))
}

/// Every title heap, by address.
static HEAPS: RwLock<Vec<Arc<NativeHeap>>> = RwLock::new(Vec::new());

/// A title descriptor heap was made (`create_heap`, switch on).
pub(crate) fn register(start: u64, kind: u32, count: u32, visible: bool) {
    let mut heaps = HEAPS.write().unwrap_or_else(|e| e.into_inner());
    heaps.retain(|h| h.start != start);
    // 12-20 (pooltables). The first big view heap takes the pool's slots; a
    // heap that goes (`forget`, or made again here) gives them back.
    let taken = heaps.iter().any(|h| h.ring.size() > 0);
    let pool = pool_for(pool_enabled(), kind, visible, count, taken, if pool_enabled() { ring_slots_wanted() } else { 0 });
    heaps.push(Arc::new(NativeHeap::new(start, kind, count, visible, pool)));
}

/// The title's heap at `start` is gone.
pub(crate) fn forget(start: u64) {
    HEAPS.write().unwrap_or_else(|e| e.into_inner()).retain(|h| h.start != start);
}

/// The heap holding `handle`, and the descriptor's index.
fn find(handle: u64) -> Option<(Arc<NativeHeap>, u32)> {
    let heaps = HEAPS.read().unwrap_or_else(|e| e.into_inner());
    heaps.iter().find_map(|h| h.index(handle).map(|i| (h.clone(), i)))
}

/// The host texture of title resource `resource`, if it has one already.
fn texture_of(resource: This) -> Result<(), Why> {
    if resource.is_null() {
        return Err(Why::NoResource);
    }
    if crate::resource::buffer_bytes(resource).is_some() {
        return Err(Why::Buffer);
    }
    if crate::resource::host_existing(resource).is_some() {
        Ok(())
    } else if crate::resource::host_waits(resource) {
        Err(Why::NoHostTexture)
    } else {
        // The host refused to make one.
        Err(Why::Refused)
    }
}

/// The real render target or depth view of `r`'s texture at `at`.
fn target(r: &RtvRecord, at: D3D12_CPU_DESCRIPTOR_HANDLE, depth: bool) -> Result<Option<ID3D12Resource>, Why> {
    texture_of(r.resource)?;
    let copy = crate::resource::host_existing(r.resource).ok_or(Why::Refused)?;
    let host = host_device().ok_or(Why::NoHeap)?;
    let texture = &copy.texture;
    if depth {
        let desc = r.depth_desc();
        // SAFETY: a live texture and a slot of our heap.
        unsafe { host.device.CreateDepthStencilView(texture, desc.as_ref().map(std::ptr::from_ref), at) };
    } else {
        let desc = r.desc();
        // A view of a level or slice the host texture does not have would
        // draw into memory that is not the texture's (`host::rtv`).
        if let Some(d) = &desc
            && !in_texture(texture, &view_words(d), 2, true)
        {
            return Err(Why::Refused);
        }
        // SAFETY: a live texture and a slot of our heap.
        unsafe { host.device.CreateRenderTargetView(Some(texture), desc.as_ref().map(std::ptr::from_ref), at) };
    }
    Ok(Some(texture.clone()))
}

/// A null descriptor of heap type `kind` at `at`: a shader view of no
/// resource (it reads zeros), a render target or depth view of none, a
/// sampler of the plainest kind (the host has no null sampler). One slot
/// holds one descriptor, so a view slot is null as a shader view: the host
/// reads it the same for a table of another view type only where its
/// resource binding tier lets it.
fn null_descriptor(device: &ID3D12Device, kind: u32, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    // SAFETY: a slot of a heap of ours of type `kind`; a null resource with a
    // described shape is how the host makes a null descriptor.
    unsafe {
        match kind {
            0 => {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at);
            }
            1 => {
                let desc = D3D12_SAMPLER_DESC {
                    Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    MipLODBias: 0.0,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
                    BorderColor: [0.0; 4],
                    MinLOD: 0.0,
                    MaxLOD: f32::MAX,
                };
                device.CreateSampler(&desc, at);
            }
            2 => {
                let desc = D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_RTV::default() },
                };
                device.CreateRenderTargetView(None::<&ID3D12Resource>, Some(&desc), at);
            }
            3 => {
                let desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
                    Format: DXGI_FORMAT_D32_FLOAT,
                    ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                    Flags: D3D12_DSV_FLAG_NONE,
                    Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_DSV::default() },
                };
                device.CreateDepthStencilView(None::<&ID3D12Resource>, Some(&desc), at);
            }
            _ => {}
        }
    }
}

/// 12-20 (nulls). The real null descriptor of a shader view (`unordered` false)
/// or unordered view of no resource, at `at`. Where the title's description names
/// a shape (a dimension) the null view has it, so a program that declares the
/// view as that kind finds a null of that kind (the host has no shape-free
/// null); the format is a plain one for a texture (what a null reads or writes
/// is nothing whatever the format), the title's for a buffer. Else the plainest
/// shape, as every slot the title never wrote has ([`null_descriptor`]).
fn null_view(unordered: bool, desc: Option<&[u32; 10]>, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<(), Why> {
    let host = host_device().ok_or(Why::NoHeap)?;
    // (12-20, runs nat123/dred124: device removed, an invalid call, no GPU
    // fault) A null made from the title's description kept fields a resource-
    // less view may not have (buffer strides, flags and formats, mip and array
    // ranges), and the driver removed the device. Every null is now the plain
    // one every slot the title never wrote already has ([`null_descriptor`]),
    // which ran in every run since h108.
    let _ = (unordered, desc);
    null_descriptor(&host.device, 0, at);
    Ok(())
}

/// The real sampler of `view` at `at`, its description converted as the old
/// path converts it (`host::make`): the host's own words, or the console's.
fn sampler(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<(), Why> {
    let host = host_device().ok_or(Why::NoHeap)?;
    let desc = match view {
        // SAFETY: 13 words in the host's layout.
        View::Sampler(words) => crate::mip_bias::adjust(unsafe { std::ptr::from_ref(words).cast::<D3D12_SAMPLER_DESC>().read_unaligned() }),
        View::ConsoleSampler(words) => crate::mip_bias::adjust_console(words),
        _ => return Err(Why::Refused),
    };
    // SAFETY: a slot of our sampler heap.
    unsafe { host.device.CreateSampler(&desc, at) };
    Ok(())
}

/// A buffer view's title memory: where its buffer starts, its description in
/// the host's layout (ten words), and where its counter's buffer starts.
fn buffer_of(view: &View) -> Option<(u64, [u32; 10], Option<u64>)> {
    const BUFFER: u32 = 1;
    let start = |r: usize| crate::resource::buffer_bytes(r as This).map(|b| b.0 as u64);
    match view {
        View::Shader(r, Some(desc)) => Some((start(*r)?, *desc, None)),
        View::Unordered(r, counter, Some(desc)) => {
            let counter = match *counter {
                0 => None,
                c => Some(start(c)?),
            };
            Some((start(*r)?, *desc, counter))
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER => {
            Some((u64::from(desc[10]) | u64::from(desc[11]) << 32, desc[..10].try_into().ok()?, None))
        }
        _ => None,
    }
}

// 12-20. Use only the declared bytes. Extending a raw view to the next
// 256 bytes could expose the next material's constants.
fn raw_constant(offset: u64, size: u32, (width, flags): (u64, D3D12_RESOURCE_FLAGS)) -> Result<(u64, u32, u32), Why> {
    if size > 64 << 10 || flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) {
        return Err(Why::Constant);
    }
    // (12-20, merge with grid) raw_from's grid rules off: the constant range is whole dwords.
    let (first, dwords, shift) =
        raw_from(offset, u64::from(size), width, false).map_err(|_| Why::Constant)?.ok_or(Why::Constant)?;
    Ok((first, dwords, shift | NATIVE_RAW_CBV))
}

fn constant_probe(heap: u8, view: &View, id: u64, raw: bool, fits: bool) -> Option<Probe> {
    let flags = u8::from(raw) * viewcache::FLAG_RAW_CBV | u8::from(fits) * viewcache::FLAG_PADDED;
    Some(Probe { key: ViewKey::of(heap, flags, [id, 0], view)?, keep: None })
}

fn constant_copy(address: u64, size: u32, raw: bool) -> Option<(Arc<crate::shadow::Shadow>, bool)> {
    let bytes = constant_bytes(size);
    // At the end of an extent only the unpadded raw view may fit.
    if let Some(copy) = crate::nativemem::inside(address, u64::from(bytes)) {
        return Some((copy, true));
    }
    if raw && size < bytes {
        return Some((crate::nativemem::inside(address, u64::from(size))?, false));
    }
    None
}

// 12-20. Return zero for a real CBV or the tagged byte shift for a raw SRV.
fn constant_view(address: u64, size: u32, at: D3D12_CPU_DESCRIPTOR_HANDLE, raw: bool) -> Result<u32, Why> {
    let host = host_device().ok_or(Why::NoHeap)?;
    let device = &host.device;
    if address == 0 || size == 0 {
        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: 0, SizeInBytes: 0 };
        // SAFETY: 12-20. A null constant view in a live heap.
        unsafe { device.CreateConstantBufferView(Some(&desc), at) };
        return Ok(0);
    }
    let (copy, fits) = constant_copy(address, size, raw).ok_or(Why::Outside)?;
    constant_on(device, address, size, at, raw, &copy, fits)
}

fn constant_on(
    device: &ID3D12Device, address: u64, size: u32, at: D3D12_CPU_DESCRIPTOR_HANDLE,
    raw: bool, copy: &crate::shadow::Shadow, fits: bool,
) -> Result<u32, Why> {
    let gpu = copy.gpu(address);
    if gpu % 256 != 0 {
        if !raw {
            return Err(Why::Constant);
        }
        let (first, dwords, word) = raw_constant(copy.offset(address), size, copy.host_shape())?;
        raw_view(device, &copy.buffer, false, first, dwords, at);
        return Ok(word);
    }
    if !fits {
        return Err(Why::Outside);
    }
    let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: gpu, SizeInBytes: constant_bytes(size) };
    // SAFETY: 12-20. The whole aligned range lies in the native buffer.
    unsafe { device.CreateConstantBufferView(Some(&desc), at) };
    Ok(0)
}

/// 12-20. The real shader or unordered view of the buffer `view` names at
/// `at`, on the native extent its whole range lies in.
///
/// 12-20 (step 3). With `fallback`, a structured view the host cannot take as
/// the title wrote it (its first byte is not a whole element, or its stride
/// is one the host does not take) is made as a raw view that begins on the 16
/// bytes at or below its first byte: the slot is native, and its alternate view
/// (made beside it, with the shift) is what the native form reads.
fn buffer_view(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE, fallback: bool) -> Result<(), Why> {
    let host = host_device().ok_or(Why::NoHeap)?;
    let device = &host.device;
    let (base, words, counter) = buffer_of(view).ok_or(Why::Buffer)?;
    if matches!(view, View::Unordered(..) | View::Placed(true, ..)) {
        buffer_uav(device, base, &words, counter, at, fallback)
    } else {
        buffer_srv(device, base, &words, at, fallback)
    }
}

/// The extent's copy and the offset in its buffer of the first byte of a view
/// of a buffer at title address `base`: `count` elements of `element` bytes
/// from element `first`, if the view's whole range lies in one native extent.
/// It need not start on an element (the callers ask that where they need it).
fn in_extent(base: u64, first: u64, count: u32, element: u64) -> Result<(std::sync::Arc<crate::shadow::Shadow>, u64), Why> {
    if element == 0 {
        return Err(Why::Refused);
    }
    let start = first.checked_mul(element).and_then(|b| base.checked_add(b)).ok_or(Why::Refused)?;
    let copy = crate::nativemem::inside(start, u64::from(count) * element).ok_or(Why::Outside)?;
    let offset = copy.offset(start);
    Ok((copy, offset))
}

/// 12-20 (step 3). The raw view (R32 typeless, begun on 16 bytes) of `bytes`
/// bytes that begin at byte `at` of a buffer `width` bytes long: its first
/// dword and its dwords, and the bytes by which it begins before `at` (0, 4,
/// 8 or 12), which the shader adds to its offsets. The bytes must be whole
/// dwords on a dword.
///
/// 12-20 (grid). The start must still be on a dword (a raw load is whole
/// dwords), but the end no longer has to be: a view of 6 bytes, or of 2-byte
/// elements in an odd number, gets the dword that holds its last byte. And a
/// view that runs past the end of its buffer is cut at the buffer's last whole
/// dword (a read past it is zero on the host as on the console). `None` when
/// nothing of the view is in the buffer (it is empty, or begins past the end):
/// every read of it is zero, which a null view gives.
/// (`grid` is [`grid_enabled`]; off, the end must be on a dword too, the range
/// may not be empty or pass the buffer, and the answer is never `None`.)
fn raw_from(at: u64, bytes: u64, width: u64, grid: bool) -> Result<Option<(u64, u32, u32)>, Why> {
    if at % 4 != 0 || (!grid && (bytes % 4 != 0 || bytes == 0)) {
        return Err(misfit(Fit::Dwords));
    }
    let end = at.checked_add(bytes).ok_or_else(|| misfit(Fit::Range))?;
    let last = if grid { end.div_ceil(4).min(width / 4) } else { end / 4 };
    if grid && (bytes == 0 || at / 4 >= last) {
        return Ok(None);
    }
    let shift = at % 16;
    let first = (at - shift) / 4;
    let dwords = u32::try_from(last - first).map_err(|_| misfit(Fit::Range))?;
    if !buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, dwords, 0, true, width, false) {
        return Err(misfit(Fit::Range));
    }
    Ok(Some((first, dwords, shift as u32)))
}

/// A raw shader view of `dwords` dwords from dword `first`.
fn raw_srv_desc(first: u64, dwords: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: dwords,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    }
}

/// A raw view of `dwords` dwords from dword `first` of `buffer`, shader or
/// unordered, at `at`.
fn raw_view(device: &ID3D12Device, buffer: &ID3D12Resource, uav: bool, first: u64, dwords: u32, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    if uav {
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: first,
                    NumElements: dwords,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a live buffer, a slot of our heap, a view inside the buffer.
        unsafe { device.CreateUnorderedAccessView(buffer, None::<&ID3D12Resource>, Some(&desc), at) };
    } else {
        let desc = raw_srv_desc(first, dwords);
        // SAFETY: a live buffer, a slot of our heap, a view inside the buffer.
        unsafe { device.CreateShaderResourceView(buffer, Some(&desc), at) };
    }
}

/// 12-20 (step 3). The cause a buffer view could not be made as the title
/// wrote it, from what `buffer_view_ok` checked.
fn fit_cause(format: DXGI_FORMAT, grid: bool, first: u64, stride: u32, raw: bool) -> Fit {
    if raw {
        if !grid {
            Fit::GridRaw
        } else if format != DXGI_FORMAT_R32_TYPELESS || stride != 0 {
            Fit::Shape
        } else if first % 4 != 0 {
            Fit::Start16
        } else {
            Fit::Range
        }
    } else if stride > 0 {
        if !grid {
            Fit::GridStructured
        } else if format != DXGI_FORMAT_UNKNOWN || stride > 2048 || stride % 4 != 0 {
            Fit::Stride
        } else {
            Fit::Range
        }
    } else if !grid {
        Fit::GridTyped
    } else {
        Fit::Typed
    }
}

fn buffer_srv(device: &ID3D12Device, base: u64, words: &[u32; 10], at: D3D12_CPU_DESCRIPTOR_HANDLE, fallback: bool) -> Result<(), Why> {
    let mut desc = srv_desc(words);
    if desc.ViewDimension != D3D12_SRV_DIMENSION_BUFFER {
        return Err(Why::Refused);
    }
    // SAFETY: a buffer view's union member.
    let mut view = unsafe { desc.Anonymous.Buffer };
    let element = element_size(&desc);
    let (copy, start) = in_extent(base, view.FirstElement, view.NumElements, element)?;
    let raw = view.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let (grid, first) = (start % element == 0, start / element);
    let width = copy.host_shape().0;
    if !(grid && buffer_view_ok(desc.Format, first, view.NumElements, view.StructureByteStride, raw, width, false)) {
        // 12-20 (step 3). A structured view of bytes the host cannot take as
        // elements: a raw view of the same bytes, shifted.
        if fallback && !raw && view.StructureByteStride > 0 {
            let (first, dwords, _) =
                raw_from(start, u64::from(view.NumElements) * element, width, grid_enabled())?.ok_or_else(|| misfit(Fit::Range))?;
            raw_view(device, &copy.buffer, false, first, dwords, at);
            return Ok(());
        }
        return Err(misfit(fit_cause(desc.Format, grid, first, view.StructureByteStride, raw)));
    }
    view.FirstElement = first;
    desc.Anonymous.Buffer = view;
    // The console has no component mapping.
    desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    // SAFETY: a live buffer, a slot of our heap, a view inside the buffer.
    unsafe { device.CreateShaderResourceView(&copy.buffer, Some(&desc), at) };
    Ok(())
}

/// Bytes per element of a buffer unordered view.
fn uav_element(desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC, view: &D3D12_BUFFER_UAV) -> u64 {
    if view.StructureByteStride > 0 {
        u64::from(view.StructureByteStride)
    } else if view.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// 12-20 (step 4). The raw view of the same bytes as the buffer view `view`
/// (a shader view stays a shader view, an unordered one an unordered one) at
/// `at`: the form a program that reads a structured or typed slot as raw
/// bytes takes.
///
/// 12-20 (step 3). It begins on the 16 bytes at or below the view's first
/// byte (D3D12's rule for a raw view), not on its element: the first byte
/// may be any dword. The answer is the bytes by which it begins before the
/// view (0, 4, 8 or 12), which the native form adds to each offset it reads
/// through it ([`Shifts`]).
fn buffer_twin(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE, grid: bool) -> Result<u32, Why> {
    let host = host_device().ok_or(Why::NoHeap)?;
    let device = &host.device;
    let (uav, copy, raw) = raw_geometry(view, grid)?;
    Ok(twin_from(device, uav, &copy, raw, at))
}

/// The twin of a view whose geometry ([`raw_geometry`]) is known, made at `at`:
/// the bytes by which it begins before the view.
fn twin_from(
    device: &ID3D12Device,
    uav: bool,
    copy: &crate::shadow::Shadow,
    raw: Option<(u64, u32, u32)>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> u32 {
    let Some((first, dwords, shift)) = raw else {
        // 12-20 (grid). A view with no byte in the buffer reads zeros: its twin
        // is the null view, with nothing to add to an offset.
        null_descriptor(device, 0, at);
        return 0;
    };
    raw_view(device, &copy.buffer, uav, first, dwords, at);
    shift
}

/// 12-20 (viewcache). [`buffer_twin`] through the cache: a twin of the same view
/// of the same host copy is made once and copied (the key says the twin by
/// [`viewcache::FLAG_TWIN`]); its word is the shift.
fn twin_made(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<u32, Why> {
    let grid = grid_enabled();
    let Some(lane) = lane(0) else { return buffer_twin(view, at, grid) };
    let host = host_device().ok_or(Why::NoHeap)?;
    let device = &host.device;
    let keyed = {
        let _keying = Timer::start(T_CACHE);
        let (uav, copy, raw, base) = raw_geometry_base(view, grid)?;
        let key = if batch_enabled() {
            ViewKey::buffer(0, viewcache::FLAG_TWIN, [copy.id(), base], view)
        } else {
            ViewKey::of(0, viewcache::FLAG_TWIN, [copy.id(), base], view)
        };
        key.map(|key| (key, uav, copy, raw))
    };
    // Legacy keys reject placed buffers.
    let Some((key, uav, copy, raw)) = keyed else { return buffer_twin(view, at, grid) };
    if let Some(words) = lane.get(device, &key, at) {
        return Ok(words.rem);
    }
    // The geometry in hand names the copy the key does, so nothing can have changed
    // between the key and the descriptor.
    let made = lane.add(
        device,
        &key,
        at,
        |cell| {
            let _building = Timer::start(T_VIEW);
            Ok(Words { cbv: 0, rem: twin_from(device, uav, &copy, raw, cell), meta: 0 })
        },
        || true,
    );
    match made {
        Some(made) => made.map(|words| words.rem),
        None => Ok(twin_from(device, uav, &copy, raw, at)),
    }
}

/// 12-20 (rawbuf). How the raw view of the buffer view `view` lies: whether it
/// is an unordered one, the extent's copy it is made on, and (`None` for a
/// view with no byte in its buffer) its first dword, its dwords and the bytes
/// it begins before the view. Needs no device, so the shift of a slot can be
/// had again where the descriptor was only copied.
fn raw_geometry(view: &View, grid: bool) -> Result<(bool, Arc<crate::shadow::Shadow>, Option<(u64, u32, u32)>), Why> {
    raw_geometry_base(view, grid).map(|(uav, copy, raw, _)| (uav, copy, raw))
}

/// 12-20 (viewcache). [`raw_geometry`], also giving the address of the buffer the
/// view names.
fn raw_geometry_base(
    view: &View,
    grid: bool,
) -> Result<(bool, Arc<crate::shadow::Shadow>, Option<(u64, u32, u32)>, u64), Why> {
    let (uav, base, first, count, element) = buffer_span(view)?;
    let (copy, start) = in_extent(base, first, count, element)?;
    let raw = raw_from(start, u64::from(count) * element, copy.host_shape().0, grid)?;
    Ok((uav, copy, raw, base))
}

/// 12-20 (viewcache). Where a buffer view lies, before the host copy is looked
/// for: whether it is an unordered one, the address of its buffer, its first
/// element and count, and the bytes in an element.
fn buffer_span(view: &View) -> Result<(bool, u64, u64, u32, u64), Why> {
    let (uav, base, first, count, element, _) = buffer_details(view)?;
    Ok((uav, base, first, count, element))
}

/// One decode supplies both the extent and the primary type. The batch path
/// also uses that same extent to construct a raw descriptor on a miss.
fn buffer_details(view: &View) -> Result<(bool, u64, u64, u32, u64, Option<usize>), Why> {
    let (base, words, _) = buffer_of(view).ok_or(Why::Buffer)?;
    let uav = matches!(view, View::Unordered(..) | View::Placed(true, ..));
    // The view's first element and count, and the bytes in an element.
    let (first, count, element, stride, raw) = if uav {
        let desc = uav_desc(&words);
        if desc.ViewDimension != D3D12_UAV_DIMENSION_BUFFER {
            return Err(Why::Refused);
        }
        // SAFETY: a buffer view's union member.
        let buffer = unsafe { desc.Anonymous.Buffer };
        (buffer.FirstElement, buffer.NumElements, uav_element(&desc, &buffer),
            buffer.StructureByteStride, buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0)
    } else {
        let desc = srv_desc(&words);
        if desc.ViewDimension != D3D12_SRV_DIMENSION_BUFFER {
            return Err(Why::Refused);
        }
        // SAFETY: a buffer view's union member.
        let buffer = unsafe { desc.Anonymous.Buffer };
        (buffer.FirstElement, buffer.NumElements, element_size(&desc),
            buffer.StructureByteStride, buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0)
    };
    let kind = (stride > 0 || raw).then_some(usize::from(stride == 0) * 2 + usize::from(uav));
    Ok((uav, base, first, count, element, kind))
}

/// 12-20 (rawbuf). The kinds of buffer view made as raw views, for the counts:
/// structured shader, structured unordered, raw shader, raw unordered.
const RAW_KINDS: usize = 4;
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
const RAW_KIND_NAMES: [&str; RAW_KINDS] = ["structured shader", "structured unordered", "raw shader", "raw unordered"];

/// 12-20 (rawbuf). Which raw kind the buffer view `view` is, if it is made as a
/// raw view with `LARP_NATIVE_RAWBUF`: a structured or raw one. None for a
/// typed view (its own descriptor stays), a constant view and what is no buffer.
fn raw_kind(view: &View) -> Option<usize> {
    let (_, words, _) = buffer_of(view)?;
    let uav = matches!(view, View::Unordered(..) | View::Placed(true, ..));
    let (structured, raw) = if uav {
        let desc = uav_desc(&words);
        if desc.ViewDimension != D3D12_UAV_DIMENSION_BUFFER {
            return None;
        }
        // SAFETY: a buffer view's union member.
        let b = unsafe { desc.Anonymous.Buffer };
        (b.StructureByteStride > 0, b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0)
    } else {
        let desc = srv_desc(&words);
        if desc.ViewDimension != D3D12_SRV_DIMENSION_BUFFER {
            return None;
        }
        // SAFETY: a buffer view's union member.
        let b = unsafe { desc.Anonymous.Buffer };
        (b.StructureByteStride > 0, b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0)
    };
    (structured || raw).then_some(usize::from(!structured) * 2 + usize::from(uav))
}

/// 12-20 (rawbuf). The raw primary of the buffer view `view` at `at`: the bytes
/// it begins before the view (the remainder, 0, 4, 8 or 12). Whole dwords, cut at
/// the buffer's end, as the grid rules have it; a view with nothing in its
/// buffer is the null view.
fn raw_primary(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<u32, Why> {
    buffer_twin(view, at, true)
}

/// 12-20 (rawbuf). The remainder of the slot made from `what`, where only the
/// descriptor was copied (a copy from a view heap that holds no per-slot table):
/// 0 for a view that is no raw primary or that cannot be found again.
fn raw_remainder(what: &What) -> u32 {
    match what {
        What::Buffer(view) if raw_kind(view).is_some() => raw_geometry(view, true).ok().and_then(|(_, _, raw)| raw).map_or(0, |(_, _, shift)| shift),
        _ => 0,
    }
}

fn buffer_uav(
    device: &ID3D12Device,
    base: u64,
    words: &[u32; 10],
    counter: Option<u64>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    fallback: bool,
) -> Result<(), Why> {
    let mut desc = uav_desc(words);
    if desc.ViewDimension != D3D12_UAV_DIMENSION_BUFFER {
        return Err(Why::Refused);
    }
    // SAFETY: a buffer view's union member.
    let mut view = unsafe { desc.Anonymous.Buffer };
    let raw = view.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    let element = uav_element(&desc, &view);
    let (copy, start) = in_extent(base, view.FirstElement, view.NumElements, element)?;
    let (grid, first) = (start % element == 0, start / element);
    let width = copy.host_shape().0;
    // 12-20 (step 3). A structured view with no counter that the host cannot
    // take as elements: a raw view of the same bytes, shifted (as for a shader view).
    let primary = grid && buffer_view_ok(desc.Format, first, view.NumElements, view.StructureByteStride, raw, width, true);
    if !primary && counter.is_none() && fallback && !raw && view.StructureByteStride > 0 {
        let (first, dwords, _) =
            raw_from(start, u64::from(view.NumElements) * element, width, grid_enabled())?.ok_or_else(|| misfit(Fit::Range))?;
        raw_view(device, &copy.buffer, true, first, dwords, at);
        return Ok(());
    }
    if !grid {
        return Err(misfit(fit_cause(desc.Format, false, first, view.StructureByteStride, raw)));
    }
    view.FirstElement = first;
    // The counter lies in a buffer the title gave, where its description
    // says: in the same extent, on the 4096 bytes the host asks.
    let counted = match counter {
        None => {
            view.CounterOffsetInBytes = 0;
            false
        }
        Some(_) if view.StructureByteStride == 0 => return Err(misfit(Fit::Counter)),
        Some(at_counter) => {
            let place = at_counter.checked_add(view.CounterOffsetInBytes).ok_or(Why::Refused)?;
            let held = crate::nativemem::inside(place, 4).ok_or(Why::Outside)?;
            let offset = held.offset(place);
            if !std::sync::Arc::ptr_eq(&held, &copy) || offset % 4096 != 0 {
                return Err(misfit(Fit::Counter));
            }
            view.CounterOffsetInBytes = offset;
            true
        }
    };
    if !primary {
        return Err(misfit(fit_cause(desc.Format, true, first, view.StructureByteStride, raw)));
    }
    desc.Anonymous.Buffer = view;
    let counter_resource: Option<&ID3D12Resource> = counted.then_some(&copy.buffer);
    // SAFETY: a live buffer (and its counter in it), a slot of our heap, a
    // view inside the buffer.
    unsafe { device.CreateUnorderedAccessView(&copy.buffer, counter_resource, Some(&desc), at) };
    Ok(())
}

/// The key of the record at `handle`: its generation above, its entry
/// below; 0 where the record is not a view's (freed or written over).
fn record_key(handle: u64) -> u64 {
    let [tag, i, generation] = read_record::<3>(handle);
    if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 }
}

/// Keys of the slots of render target and depth views, which carry no
/// generation of the title's: each write is the next number.
fn target_key() -> u64 {
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    u64::from(RTV_KEY) << 32 | u64::from(SERIAL.fetch_add(1, Relaxed).wrapping_add(1))
}
const RTV_KEY: u32 = u32::from_le_bytes(*b"nTGT");

/// The kind of a view the title created.
fn kind_of(view: &View) -> Kind {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Kind::Srv,
        View::Unordered(..) | View::Placed(true, ..) => Kind::Uav,
        View::Constant(..) => Kind::Cbv,
        View::Sampler(_) | View::ConsoleSampler(_) => Kind::Sampler,
    }
}

/// What of `view` can be made natively now.
fn resolve(view: &View) -> Result<What, Why> {
    const BUFFER: u32 = 1;
    let is_buffer = |r: usize| r != 0 && crate::resource::buffer_bytes(r as This).is_some();
    match view {
        // What lies in a native extent is judged where the descriptor is
        // made ([`buffer_view`]), which says why one is left.
        View::Constant(..) => Ok(What::Buffer(view.clone())),
        View::Sampler(_) | View::ConsoleSampler(_) => Ok(What::Sampler(view.clone())),
        // 12-20 (nulls). A view with no resource is a null view on the console: a
        // native null slot of its kind (made, keyed by the title's record), not a hole.
        View::Shader(0, desc) => Ok(What::Null { unordered: false, desc: *desc }),
        View::Unordered(0, _, desc) => Ok(What::Null { unordered: true, desc: *desc }),
        View::Shader(r, _) | View::Unordered(r, _, _) if is_buffer(*r) => Ok(What::Buffer(view.clone())),
        View::Shader(r, _) => texture_of(*r as This).map(|()| What::Shader(view.clone())),
        View::Unordered(r, _, _) => texture_of(*r as This).map(|()| What::Unordered(view.clone())),
        View::Placed(_, resource, _) if resource[0] == BUFFER => Ok(What::Buffer(view.clone())),
        // Where the texture is lives in memory the title can place another
        // texture at: the old path follows that (`stage::changed`).
        View::Placed(true, ..) => Err(Why::Placed),
        View::Placed(false, ..) => {
            // 12-20 (nulls). A view of the texture registry (a texture the title
            // placed where no object lies, or a mip handle's) is made where the
            // descriptor is: `host::make` finds the entry's host texture (making it
            // if no draw has yet, as the old path's slot making does) and
            // makes the view on it. The texture's bytes go up at the next submission,
            // ahead of the lists (`texevents`), as they do for any entry; no
            // list is waited for here. An entry the registry has none for
            // (no entry yet, another description) is refused at the making, counted.
            if crate::texevents::takes(view) {
                return Ok(What::Shader(view.clone()));
            }
            match placed_texture(view) {
                Some(found @ View::Shader(r, _)) => texture_of(r as This).map(|()| What::Shader(found)),
                _ => Err(Why::Placed),
            }
        }
    }
}

/// The title created `view` at `handle` (its record is written already).
pub(crate) fn view_created(handle: u64, view: &View) {
    view_created_from(handle, view, CbvReturn(std::ptr::null()));
}

pub(super) fn view_created_from(handle: u64, view: &View, caller: CbvReturn) {
    if handle == 0 {
        return;
    }
    let _timer = Timer::start(T_VIEW);
    let kind = kind_of(view);
    let Some((heap, index)) = find(handle) else {
        COUNTS.view(kind, Why::NoHeap);
        return;
    };
    // 12-20 (perf). A constant view the title writes into a slot that holds
    // that very view is not made again: the descriptor and the words stay, the
    // slot takes the new record's key. Counted as made, as it would have been.
    if perf_enabled()
        && let Some(cbv_word) = reuse_constant(&heap, index, handle, view)
    {
        if let Some(callers) = CBV_CALLERS.get()
            && cbv_word != 0
        {
            callers.count(caller, true);
        }
        COUNTS.spot(Spot::ViewSkipped, 1);
        COUNTS.view(kind, Why::Native);
        return;
    }
    let made = slot_for(&heap, index, handle, view);
    // 12-20. Only the original device call counts here. Table fills and
    // copies can try the same view again without a new allocation.
    if kind == Kind::Cbv && let Some(callers) = CBV_CALLERS.get() {
        match &made {
            Ok(slot) if slot.cbv_word != 0 => callers.count(caller, true),
            Err(Why::Constant) => callers.count(caller, false),
            _ => {}
        }
    }
    finish(&heap, index, kind, made);
}

/// 12-20 (perf). If `view` is a constant view and the slot `index` holds that
/// very view already, the slot is now the record at `handle`'s and its raw
/// constant word comes back; nothing is made.
fn reuse_constant(heap: &NativeHeap, index: u32, handle: u64, view: &View) -> Option<u32> {
    if batch_enabled() && index >= heap.count {
        return None;
    }
    let View::Constant(address, size) = view else { return None };
    let key = record_key(handle);
    if key == 0 {
        return None;
    }
    heap.slots_of(index).reuse_constant(index, key, *address, *size)
}

/// The native slot `index` of `heap` for `view`, the title's view at
/// `handle` (its record is written already).
fn slot_for(heap: &NativeHeap, index: u32, handle: u64, view: &View) -> Result<Slot<ID3D12Resource>, Why> {
    let what = resolve(view)?;
    let key = record_key(handle);
    if key == 0 {
        return Err(Why::Refused);
    }
    let (keep, cbv_word) = heap.make(index, &what)?;
    Ok(Slot { key, what, keep, cbv_word })
}

/// The title created a render target view (`depth` false) or depth view of
/// `record` at `handle`.
pub(crate) fn target_created(handle: u64, record: RtvRecord, depth: bool) {
    if handle == 0 {
        return;
    }
    let _timer = Timer::start(T_VIEW);
    let kind = if depth { Kind::Dsv } else { Kind::Rtv };
    let Some((heap, index)) = find(handle) else {
        COUNTS.view(kind, Why::NoHeap);
        return;
    };
    let what = if depth { What::Dsv(record) } else { What::Rtv(record) };
    let made = heap.make(index, &what).map(|(keep, cbv_word)| Slot { key: target_key(), what, keep, cbv_word });
    finish(&heap, index, kind, made);
}

/// Makes the slot native, or not native (a later write that is left to the
/// old path must not leave the earlier descriptor looking current).
fn finish(heap: &NativeHeap, index: u32, kind: Kind, made: Result<Slot<ID3D12Resource>, Why>) {
    match made {
        Ok(slot) => {
            heap.store(index, slot);
            COUNTS.view(kind, Why::Native);
        }
        Err(why) => {
            heap.drop_slot(index, Some(hole_code(kind as usize, why)));
            COUNTS.view(kind, why);
        }
    }
}

/// The row of the tables of slots left that a native slot's source falls in.
fn row_of(what: &What) -> usize {
    match what {
        What::Shader(_) | What::Null { unordered: false, .. } => Kind::Srv as usize,
        What::Unordered(_) | What::Null { unordered: true, .. } => Kind::Uav as usize,
        What::Rtv(_) => Kind::Rtv as usize,
        What::Dsv(_) => Kind::Dsv as usize,
        What::Sampler(_) => Kind::Sampler as usize,
        What::Buffer(View::Constant(..)) => Kind::Cbv as usize,
        What::Buffer(View::Unordered(..) | View::Placed(true, ..)) => Kind::Uav as usize,
        What::Buffer(_) => Kind::Srv as usize,
    }
}

/// A hole's code as the row and the reason it was left.
fn hole_of(code: u16) -> (usize, Why) {
    const ALL: [Why; WHYS] = [
        Why::Native,
        Why::Buffer,
        Why::NoResource,
        Why::NoHostTexture,
        Why::Refused,
        Why::Placed,
        Why::NoHeap,
        Why::Sampler,
        Why::Constant,
        Why::Outside,
        Why::Misfit,
    ];
    let (row, why) = (usize::from(code) / WHYS, usize::from(code) % WHYS);
    (row.min(NO_RECORD), ALL[why])
}

/// Which slots of a run are native: the runs of consecutive ones, as
/// (first, length).
fn runs(held: &[bool]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut k = 0;
    while k < held.len() {
        if !held[k] {
            k += 1;
            continue;
        }
        let first = k;
        while k < held.len() && held[k] {
            k += 1;
        }
        out.push((first, k - first));
    }
    out
}

/// The title copied `count` descriptors of heap type `kind` from `src` to
/// `dst` (the records are copied already): the real descriptors are copied
/// between the matching host heaps, or made again where the card's copy is not
/// allowed (a source in a shader-visible heap, or ranges that overlap).
pub(crate) fn copied(kind: u32, dst: u64, src: u64, count: u32) {
    let _timer = Timer::start(T_COPY);
    let Some((to, first)) = find(dst) else {
        COUNTS.copies[COPY_LEFT].fetch_add(u64::from(count), Relaxed);
        COUNTS.spot(Spot::CopyDstOut, u64::from(count));
        return;
    };
    let n = count.min(to.limit().saturating_sub(first));
    // 12-20 (step 3). Slots past the host heap's are in no slot of it.
    COUNTS.spot(Spot::CopyDstPast, u64::from(count - n));
    let from = find(src);
    let held: Vec<Option<Slot<ID3D12Resource>>> = (0..n)
        .map(|k| from.as_ref().and_then(|(heap, i)| heap.slot(i + k)))
        .collect();
    let native: Vec<bool> = held.iter().map(Option::is_some).collect();
    // What is not native over there is not over here.
    for (k, slot) in native.iter().enumerate() {
        if !slot {
            // A hole over there is one over here: the title copied a view we
            // left, for the reason it was left. A source slot with no entry
            // (never written, or in no heap of ours) is no hole.
            let code = from.as_ref().and_then(|(heap, i)| heap.slots_of(i + k as u32).hole(i + k as u32));
            to.drop_slot(first + k as u32, code);
            COUNTS.copies[COPY_LEFT].fetch_add(1, Relaxed);
            match (code, &from) {
                (Some(code), _) => {
                    let (row, why) = hole_of(code);
                    COUNTS.copy_left(row, why);
                }
                (None, None) => COUNTS.spot(Spot::CopySrcOut, 1),
                (None, Some(_)) => COUNTS.spot(Spot::CopySrcUnwritten, 1),
            }
        }
    }
    // 12-20 (perf). Slots of the destination made already for the very record
    // they are copied from (a fill or an earlier copy put it there): their
    // descriptor and words are right, so nothing is copied or made for them.
    let perf = perf_enabled();
    let same: Vec<bool> = if perf && !(batch_enabled() && (first >= to.count || from.as_ref().is_some_and(|(h, i)| *i >= h.count))) {
        (0..n)
            .map(|k| held[k as usize].as_ref().is_some_and(|slot| to.slots_of(first + k).made_for(first + k, slot.key)))
            .collect()
    } else {
        Vec::new()
    };
    let free = |k: usize| same.get(k).copied().unwrap_or(false);
    let found = runs(&native);
    // Whether the card copies a run (as it did, judged once, before any copy).
    let carded: Vec<bool> = found
        .iter()
        .map(|&(start, len)| {
            from.as_ref().is_some_and(|(heap, i)| {
                let apart = !Arc::ptr_eq(heap, &to) || i + (start + len) as u32 <= first + start as u32 || first + (start + len) as u32 <= i + start as u32;
                // 12-20 (pooltables). Not into the pool's slots: `make` judges those
                // (a buffer view has no alternate view there).
                let own = first + (start + len) as u32 <= to.count;
                !heap.visible
                    && heap.kind == to.kind
                    && to.kind == kind
                    && apart
                    && own
                    && heap.side().is_some()
                    && host_device().is_some()
                    // 12-20. A raw constant must have a word wherever it can be read.
                    && to.side().is_some_and(|d| !to.visible || to.kind != 0 || d.shifts.is_some() || !native_raw_cbv())
            })
        })
        .collect();
    // 12-20 (perf). From another heap (nothing a copy writes is read by another),
    // the card's runs go in one `CopyDescriptors`, not one call each; the slots
    // found right are left out of it.
    let batched = perf && from.as_ref().is_some_and(|(heap, _)| !Arc::ptr_eq(heap, &to));
    if batched
        && let Some((heap, i)) = &from
        && let (Some(s), Some(d), Some(host)) = (heap.side(), to.side(), host_device())
    {
        let (mut dsts, mut srcs, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
        for (&(start, len), &card) in found.iter().zip(&carded) {
            if !card {
                continue;
            }
            let todo: Vec<bool> = (start..start + len).map(|k| !free(k)).collect();
            for (at, size) in runs(&todo) {
                let k = (start + at) as u32;
                dsts.push(d.cpu(first + k));
                srcs.push(s.cpu(i + k));
                sizes.push(size as u32);
            }
        }
        if !sizes.is_empty() {
            // SAFETY: each range lies in a live host heap of the same type, the
            // source one not shader-visible and not the destination heap, so no
            // range overlaps another; `sizes` gives both sides' ranges their length.
            unsafe {
                host.device.CopyDescriptors(
                    sizes.len() as u32,
                    dsts.as_ptr(),
                    Some(sizes.as_ptr()),
                    sizes.len() as u32,
                    srcs.as_ptr(),
                    Some(sizes.as_ptr()),
                    D3D12_DESCRIPTOR_HEAP_TYPE(kind as i32),
                )
            };
        }
    }
    for (&(start, len), &card) in found.iter().zip(&carded) {
        if card
            && let Some((heap, i)) = &from
            && let (Some(s), Some(d), Some(host)) = (heap.side(), to.side(), host_device())
        {
            if !batched {
                // SAFETY: both ranges lie in live host heaps of the same type,
                // the source one not shader-visible, and they do not overlap.
                unsafe {
                    host.device.CopyDescriptorsSimple(
                        len as u32,
                        d.cpu(first + start as u32),
                        s.cpu(i + start as u32),
                        D3D12_DESCRIPTOR_HEAP_TYPE(kind as i32),
                    )
                };
            }
            for k in start..start + len {
                if batched && free(k) {
                    COUNTS.spot(Spot::CopySkipped, 1);
                    continue;
                }
                if let Some(slot) = held[k].clone() {
                    // 12-20 (step 4). The card's copy is of the slots only: the
                    // alternate view is made again from what the slot was made from.
                    // 12-20 (rawbuf). With raw primaries the copied descriptor is the view
                    // and the slot's word is its remainder (or a raw constant's own word).
                    to.word(d, first + k as u32, &slot.what, None, slot.cbv_word);
                    to.set_meta(d, first + k as u32, slot_meta(&slot.what, slot.cbv_word));
                    // 12-20 (grid). A raw primary the source made for a view off its
                    // grid stands only where a twin goes with it: else this heap makes
                    // the slot by its own rules (a hole, if the view is off its grid).
                    if to.primary_unsafe(first + k as u32, &slot.what) {
                        match to.make(first + k as u32, &slot.what) {
                            Ok((keep, cbv_word)) => to.store(first + k as u32, Slot { keep, cbv_word, ..slot }),
                            Err(why) => {
                                let row = row_of(&slot.what);
                                to.drop_slot(first + k as u32, Some(hole_code(row, why)));
                                COUNTS.copies[COPY_LEFT].fetch_add(1, Relaxed);
                                COUNTS.copy_left(row, why);
                            }
                        }
                        continue;
                    }
                    to.store(first + k as u32, slot);
                }
            }
            COUNTS.copies[COPY_FAST].fetch_add(len as u64, Relaxed);
            continue;
        }
        for k in start..start + len {
            let Some(slot) = held[k].clone() else { continue };
            // 12-20 (perf). Made for this very record already: counted as made again.
            if free(k) {
                COUNTS.spot(Spot::CopySkipped, 1);
                COUNTS.copies[COPY_REMADE].fetch_add(1, Relaxed);
                continue;
            }
            match to.make(first + k as u32, &slot.what) {
                Ok((keep, cbv_word)) => {
                    to.store(first + k as u32, Slot { keep, cbv_word, ..slot });
                    COUNTS.copies[COPY_REMADE].fetch_add(1, Relaxed);
                }
                Err(why) => {
                    let row = row_of(&slot.what);
                    to.drop_slot(first + k as u32, Some(hole_code(row, why)));
                    COUNTS.copies[COPY_LEFT].fetch_add(1, Relaxed);
                    COUNTS.copy_left(row, why);
                }
            }
        }
    }
}

thread_local! {
    /// The entries of the layout of the fill this thread is in.
    static ENTRIES: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The title's own fill (`crate::tablefill::filled`, called after it) wrote
/// the records of the table at `table` laid out by `layout`. The hook sees
/// the destination (the table's address and the layout's entries, each a
/// slot index) but not the sources, which the title's fill reads from its
/// binding block: so the slots are made again from the records the fill left
/// in them (each names the view entry the title created), not copied from
/// their sources. A table that lies in no title heap of ours is counted and
/// left.
pub(crate) fn filled(table: u64, layout: u64) {
    let _timer = Timer::start(T_FILL);
    let perf = perf_enabled();
    let found = batch_enabled().then(|| find(table));
    // A replay recording needs the full layout decode below.
    if let Some(Some((heap, first))) = &found
        && heap.raw && *first >= heap.count
        && let Some(count) = crate::tablefill::dense_run(layout)
        && batch::fill(heap, *first, table, count)
    {
        COUNTS.spot(Spot::PoolFilled, 1);
        return;
    }
    ENTRIES.with(|scratch| {
        let mut entries = scratch.borrow_mut();
        entries.clear();
        let described = crate::tablefill::Described::Transient(layout);
        let slots = crate::tablefill::entries(described, &mut entries);
        let Some((heap, first)) = found.unwrap_or_else(|| find(table)) else {
            COUNTS.copies[FILL_NO_HEAP].fetch_add(1, Relaxed);
            no_heap(table, if slots.is_some() { entries.len() as u64 } else { 0 });
            return;
        };
        if slots.is_none() {
            COUNTS.spot(Spot::FillNoLayout, 1);
            return;
        }
        // 12-20 (pooltables). A table in the pool's slots: counted apart. The
        // title's fill just wrote its records over what the page held before
        // (a recycled page); each slot below is made again from them, so a slot
        // a later fill writes replaces the earlier descriptor in place.
        let pooled = first >= heap.count;
        if pooled {
            COUNTS.spot(Spot::PoolFilled, 1);
            // 12-20 (ring). How many slots the table has, for a draw that reads
            // it by a computed index and so has no span of its own.
            heap.note_extent(first, entries.iter().map(|e| (e & crate::tablefill::INDEX) + 1).max().unwrap_or(0));
        }
        let limit = heap.limit();
        // A rejected batch must resolve resource identity as well. Never
        // trust an old record key over a remap or a previous cached block.
        let perf = perf && !(pooled && batch_enabled());
        for &entry in entries.iter() {
            let index = first.saturating_add(entry & crate::tablefill::INDEX);
            let in_pool = index >= heap.count;
            // 12-20 (perf). A slot made already for the record the fill left in it
            // (the same view generation) holds that view's descriptor and words:
            // nothing is made again, and the ring's copy of its table stays current.
            // Counted as made, as it was.
            if perf && index < limit && heap.slots_of(index).made_for(index, record_key(heap.handle(index))) {
                if in_pool {
                    COUNTS.spot(Spot::PoolMade, 1);
                    COUNTS.spot(Spot::PoolReplaced, 1);
                }
                COUNTS.spot(Spot::FillSkipped, 1);
                COUNTS.copies[FILL_MADE].fetch_add(1, Relaxed);
                continue;
            }
            // 12-20 (step 3). The row of the slot's view, for the count of why it is left.
            let (row, made) = if index >= limit {
                (NO_RECORD, Err(Why::NoHeap))
            } else {
                // 12-20 (viewcache). With the switch, the decode of an entry's record is
                // kept by its record key (`decode`); the title's view list is not locked for it.
                match decode(heap.handle(index)) {
                    // 12-20 (step 3). An entry the fill left as zeros is no
                    // view and no hole: it reads null, here as on the console
                    // (`table` takes it so), not "left to the old path".
                    None if read_record::<3>(heap.handle(index)) == [0; 3] => {
                        // 12-20 (perf). A slot with no entry is empty already.
                        if !(perf && heap.slots_of(index).is_vacant(index)) {
                            heap.drop_slot(index, None);
                        }
                        COUNTS.spot(Spot::FillNull, 1);
                        continue;
                    }
                    None => (NO_RECORD, Err(Why::NoResource)),
                    Some(view) => (kind_of(&view) as usize, slot_for(&heap, index, heap.handle(index), &view)),
                }
            };
            match made {
                Ok(slot) => {
                    if in_pool {
                        COUNTS.spot(Spot::PoolMade, 1);
                        if heap.pooled.has(index) {
                            COUNTS.spot(Spot::PoolReplaced, 1);
                        }
                    }
                    heap.store(index, slot);
                    COUNTS.copies[FILL_MADE].fetch_add(1, Relaxed);
                }
                Err(why) => {
                    // 12-20 (perf). A slot that is that hole already is left as it is.
                    if index < limit && !(perf && heap.slots_of(index).hole(index) == Some(hole_code(row, why))) {
                        heap.drop_slot(index, Some(hole_code(row, why)));
                    }
                    if in_pool {
                        COUNTS.spot(Spot::PoolLeft, 1);
                    }
                    COUNTS.copies[FILL_LEFT].fetch_add(1, Relaxed);
                    COUNTS.fill_left(row, why);
                }
            }
        }
    });
}

/// 12-20 (step 3). A table the title filled at `table` lies in no heap of ours:
/// say where it lies (`slots` of its entries). The first few of each kind
/// are logged with their addresses.
fn no_heap(table: u64, slots: u64) {
    static SAID: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
    let (pool_from, pool_to) = crate::heapfeed::transient_range();
    let past = HEAPS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|h| {
            let step = u64::from(super::increment(h.kind).unwrap_or(0));
            table >= h.start && table < h.start + step * u64::from(h.title)
        })
        .map(|h| (h.start, h.title, h.count));
    let (tables, kind) = if table >= pool_from && table < pool_to {
        ([Spot::PoolTables, Spot::PoolSlots], 0)
    } else if past.is_some() {
        ([Spot::PastTables, Spot::PastSlots], 1)
    } else if crate::nativemem::inside(table, 32).is_some() {
        ([Spot::ExtentTables, Spot::ExtentSlots], 2)
    } else {
        ([Spot::OtherTables, Spot::OtherSlots], 3)
    };
    COUNTS.spot(tables[0], 1);
    COUNTS.spot(tables[1], slots);
    if SAID[kind].fetch_add(1, Relaxed) < 4 {
        tracing::info!(
            table = format_args!("{table:#x}"),
            slots,
            pool = format_args!("{pool_from:#x}..{pool_to:#x}"),
            heap = ?past.map(|(start, title, held)| (format!("{start:#x}"), title, held)),
            "native descriptors: a table filled in no heap of ours lies {}",
            ["in the transient pool", "in a title heap, past the slots the host heap holds", "in native memory, not the pool", "elsewhere"][kind]
        );
    }
}

/// 12-20. Keep the owner with the list as well as the D3D12 heap.
/// Its slots hold the textures even after the title releases the heap.
pub(crate) fn binding(title: &super::Heap) -> Option<Arc<NativeHeap>> {
    let (heap, _) = find(title.start)?;
    if heap.start != title.start || heap.kind != title.desc.kind || heap.kind > 1 || !heap.visible {
        return None;
    }
    let side = heap.side()?;
    // 12-20. Without the table the shader cannot distinguish a raw
    // constant from a CBV, even when it knows the slot at compile time.
    if heap.roomy() && native_raw_cbv() && side.shifts.is_none() {
        return None;
    }
    Some(heap)
}

/// Why a run of slots cannot be bound as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableWhy {
    /// Not in a heap of the title's, or not a shader-visible one.
    NoHeap,
    /// The slot at this offset is not native and the title wrote a view
    /// there (a buffer outside native memory, a texture without a host
    /// copy). A slot the title never wrote is null, not a hole.
    Hole(u32),
    /// The slot at this offset was changed since its view was made.
    Stale(u32),
    /// 12-20 (twins). A program that reads alternate views of a table has, in
    /// it, a slot that holds a buffer view with no alternate view (it would read
    /// null): at this offset for a table with a span, else how many such slots
    /// the heap has.
    NoTwin(u32),
}

/// A run of native slots a draw can bind as it is.
pub(crate) struct Table {
    /// For `SetDescriptorHeaps`.
    pub(crate) heap: ID3D12DescriptorHeap,
    /// For `SetGraphicsRootDescriptorTable`: the host heap's GPU start moved
    /// to the table's first slot.
    #[allow(dead_code)]
    pub(crate) gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The index of the first slot: the title's table base index, or (12-20,
    /// ring) for a table of the transient pool the index of its copy in the ring.
    pub(crate) first: u32,
    /// A ring generation or immutable block. Each recording keeps its
    /// leases until reset, after the last submission has finished.
    pub(crate) lease: Option<Arc<TableLease>>,
}

/// 12-20 (ring). The table of `count` slots from the pool's slot `first`, as a
/// copy in the ring (empty tables read nothing: the ring's first slot).
fn ring_table(heap: &NativeHeap, side: &Side, first: u32, count: u32) -> Result<Table, TableWhy> {
    let (at, lease) = if count == 0 {
        (heap.count, None)
    } else {
        let (at, lease) = heap.ring_copy(side, first, count).ok_or(TableWhy::NoHeap)?;
        (at, Some(lease))
    };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: side.gpu + u64::from(at) * u64::from(side.step) };
    Ok(Table { heap: side.heap.clone(), gpu, first: at, lease })
}

/// Check this before consulting the staged slot map, including its thread-local
/// judgement cache. A filled block replaces the entire logical range at once.
fn cached_table(heap: &NativeHeap, side: &Side, first: u32, count: u32) -> Option<Result<Table, TableWhy>> {
    let cache = heap.tables.as_ref()?;
    let place = first.checked_sub(heap.count)?;
    Some(cache.bind(place, count)?.map(|(offset, lease)| {
        let first = heap.count + offset;
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: side.gpu + u64::from(first) * u64::from(side.step) };
        Table { heap: side.heap.clone(), gpu, first, lease: Some(lease) }
    }))
}

/// 12-20 (nativewrites). A program bound natively that stores (UAVs) writes the
/// host copies its unordered buffer views show, as a program the old binder binds
/// does: the same declarations are made for them in `list` ([`crate::shadow::Shadow`]
/// `refresh`, then `gpu_writes`), so no later refresh copies title memory over what
/// the GPU wrote (the indirect arguments of CS_ResetMaterialTilesIndirectArgs, the
/// ray counter of CS_GenerateRayCoords) and the range is copied back to title
/// memory once the list has run. The table at the title's handle `handle`, `count`
/// slots (the fill's extent, capped at 256, for an unknown span). The number of
/// ranges declared.
pub(crate) fn declare_writes(list: &crate::host::HostList, handle: u64, count: u32) -> u32 {
    let Some((heap, first)) = find(handle) else { return 0 };
    let n = if count > 4096 { heap.extent(first).max(1).min(256) } else { count };
    let mapped = heap.tables.as_ref().and_then(|c| c.snapshot(first.checked_sub(heap.count)?, n));
    let mut declared = 0;
    for k in 0..n {
        let i = first + k;
        let owned;
        let slot = if let Some((block, offset)) = &mapped {
            &block.slots[*offset + k as usize]
        } else {
            let Some(slot) = heap.slot(i) else { continue };
            owned = slot;
            &owned
        };
        let What::Buffer(view) = &slot.what else { continue };
        if !matches!(view, View::Unordered(..) | View::Placed(true, ..)) {
            continue;
        }
        let Ok((_, base, element_first, elements, element)) = buffer_span(view) else { continue };
        let Ok((copy, _)) = in_extent(base, element_first, elements, element) else { continue };
        let address = base + element_first * element;
        let len = u64::from(elements) * element;
        if len == 0 {
            continue;
        }
        copy.refresh(list, address, len, crate::askwhy::Ask::sized(crate::askwhy::Who::TableUav, len));
        copy.gpu_writes(list, address, len);
        declared += 1;
        if write_trace() && WRITE_TRACES.fetch_add(1, Relaxed) < 24 {
            WRITES.lock().unwrap_or_else(|e| e.into_inner()).push(TracedWrite { address, len, copy: copy.id(), reads: 0 });
            tracing::info!(
                list = list.id(), epoch = list.indirect_epoch(), copy = copy.id(),
                "native write trace: slot {i} writes title {address:#x}+{len:#x}, its copy spans {:x?} (fed {}, the layer's own {}, a buffer object's {})",
                copy.span(),
                copy.fed(),
                copy.only_held(),
                copy.has_uploaded()
            );
        }
    }
    declared
}

/// 12-20 (nativewrites). `LARP_NATIVE_WRITE_TRACE=1`: the first declarations of
/// native writes, and the first indirect argument reads after one, logged.
fn write_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_NATIVE_WRITE_TRACE").is_ok_and(|v| v.trim() == "1"))
}
static WRITE_TRACES: AtomicU64 = AtomicU64::new(0);
struct TracedWrite {
    address: u64,
    len: u64,
    copy: u64,
    reads: u8,
}

static WRITES: Mutex<Vec<TracedWrite>> = Mutex::new(Vec::new());

// Prefer a narrow UAV over a whole-heap declaration. Earlier, unrelated
// indirect draws must not spend the trace budget for a later dispatch.
fn overlap_copy(writes: &mut [TracedWrite], address: u64, len: u64) -> Option<u64> {
    if len == 0 {
        return None;
    }
    let w = writes.iter_mut().rev()
        .filter(|w| address < w.address.saturating_add(w.len) && w.address < address.saturating_add(len))
        .min_by_key(|w| w.len)?;
    if w.reads >= 8 {
        return None;
    }
    w.reads += 1;
    Some(w.copy)
}

pub(crate) fn traced_write(address: u64, len: u64) -> Option<u64> {
    if !write_trace() || WRITE_TRACES.load(Relaxed) == 0 {
        return None;
    }
    overlap_copy(&mut WRITES.lock().unwrap_or_else(|e| e.into_inner()), address, len)
}

// Include constants at the end of long fixed tables. A computed index
// supplies no upper bound to sample.
fn dump_offsets(count: u32) -> impl Iterator<Item = u32> {
    let n = if count == u32::MAX { 24 } else { count };
    (0..n.min(24)).chain(n.saturating_sub(24).max(24)..n)
}

/// 12-20 (slotdump). For `LARP_NATIVE_SLOT_DUMP`: the table at the title's handle
/// `handle`, one line a slot (at most 48; 24 for a table read by a computed index):
/// what the slot was made from, its raw kind, and the per-slot word (place << 4 |
/// shift | raw-constant tag) and record the native form reads for it; and the
/// heap's words 0 to 3 (limit, room, sampler limit, the per-slot table's slot).
pub(crate) fn describe(handle: u64, count: u32, bound_first: Option<u32>) -> String {
    use std::fmt::Write as _;
    let Some((heap, first)) = find(handle) else { return format!("table {handle:#x}: in no heap of ours") };
    let words: Vec<Option<u32>> = (0..4).map(|d| heap.heap_word(d)).collect();
    let mut out = format!(
        "table {handle:#x}: view heap kind {} first slot {first} (title slots {}, {}), heap words {words:?}",
        heap.kind,
        heap.count,
        if first >= heap.count { "a pool table" } else { "a title table" }
    );
    let side = heap.side();
    let available = heap.limit().saturating_sub(first);
    let count = if count == u32::MAX && first >= heap.count { heap.extent(first).min(24) } else { count };
    for k in dump_offsets(count).take_while(|&k| k < available) {
        let i = first + k;
        let what = match heap.slot(i) {
            Some(slot) => match &slot.what {
                What::Buffer(View::Constant(address, size)) => format!(
                    "constant {address:#x}+{size:#x} cbv_word {:#x} WC {} fed {}",
                    slot.cbv_word,
                    crate::regions::in_wc_heap(*address as usize, *size as usize),
                    crate::heapfeed::holds(*address, u64::from(*size)),
                ),
                What::Buffer(v) => format!("buffer (raw kind {:?}) {v:?}", raw_kind(v)),
                What::Shader(v) => format!("shader {v:?}"),
                What::Unordered(v) => format!("unordered {v:?}"),
                What::Sampler(_) => "sampler".to_string(),
                What::Rtv(_) => "render target".to_string(),
                What::Dsv(_) => "depth target".to_string(),
                What::Null { unordered, .. } => format!("null (unordered {unordered})"),
            },
            None => format!("not native (hole {:?})", heap.slots_of(i).hole(i)),
        };
        let visible = bound_first.and_then(|at| at.checked_add(k));
        let peek = side.and_then(|s| s.shifts.as_ref()).and_then(|s| s.peek(visible?));
        let _ = write!(out, "\n    [{k}] slot {i}");
        if let Some(place) = i.checked_sub(heap.count)
            && let Some(staged) = heap.staged.get().and_then(Option::as_ref)
        {
            let word = staged.shifts.get(place as usize).map(|w| w.load(Relaxed));
            let meta = staged.metas.get(place as usize).map(|m| m.load(Relaxed));
            let _ = write!(out, " staged {word:x?}/{meta:x?}");
        }
        let _ = write!(out, " visible {visible:?} word/record {peek:x?} {what}");
    }
    out
}

/// 12-20 (perf4). `LARP_NATIVE_JUDGED` (on unless `0`).
fn judged_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_NATIVE_JUDGED").map_or(true, |v| v.trim() != "0"))
}

thread_local! {
    /// 12-20 (perf4). The tables this thread found good: (heap start, first slot,
    /// count) to the change signature of their chunks then.
    static JUDGED: std::cell::RefCell<HashMap<(u64, u32, u32), u64, crate::host::FastHash>> =
        std::cell::RefCell::new(HashMap::default());
}
/// 12-20 (perf4). Table checks answered from [`JUDGED`].
pub(crate) static JUDGED_HITS: AtomicU64 = AtomicU64::new(0);

/// The table of `count` slots from the title's handle `handle`, if every one
/// is native and still the view of the record the title has there.
pub(crate) fn table(handle: u64, count: u32) -> Result<Table, TableWhy> {
    let (heap, first) = find(handle).ok_or(TableWhy::NoHeap)?;
    // 12-20. An interior byte must never round down to a different descriptor.
    // (12-20, pooltables) A table in the pool's slots is checked as any other.
    if !heap.visible || heap.kind > 1 || heap.handle(first) != handle || count > heap.limit().saturating_sub(first) {
        return Err(TableWhy::NoHeap);
    }
    let side = heap.side().ok_or(TableWhy::NoHeap)?;
    if let Some(result) = cached_table(&heap, side, first, count) {
        return result;
    }
    if heap.tables.is_some() && first < heap.count && count > heap.count - first {
        return Err(TableWhy::NoHeap);
    }
    // 12-20 (perf4). A table this thread found good, none of whose slots changed
    // since (the change counts of the chunks over it, read before its slots are),
    // is good still: no slot is looked at (~7.7k draws x ~200 slots a frame on the
    // five render threads otherwise). What this does not see, as the slot-by-slot
    // check would, is a record the title rewrote by a path no hook sees (the stale
    // count has been 0). `LARP_NATIVE_JUDGED=0` turns it off.
    let in_one = count == 0 || (first >= heap.count) == (first + count - 1 >= heap.count);
    let signature = if in_one && judged_on() { heap.slots_of(first).span_signature(first, count) } else { None };
    let judged_key = (heap.start, first, count);
    if let Some(sig) = signature
        && JUDGED.with(|j| j.borrow().get(&judged_key) == Some(&sig))
    {
        JUDGED_HITS.fetch_add(1, Relaxed);
        if first >= heap.count {
            return ring_table(&heap, side, first, count);
        }
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: side.gpu + u64::from(first) * u64::from(side.step) };
        return Ok(Table { heap: side.heap.clone(), gpu, first, lease: None });
    }
    for k in 0..count {
        // 12-20 (perf2). The key only: no clone of the slot per slot per draw.
        let mut found = heap.slots_of(first + k).made_key(first + k);
        // 12-20 (retry). A hole left for want of native memory is tried
        // again, once a frame, before the draw is let fall back for it.
        if found.is_none() && first + k < heap.count && heap.retry_bind(Some(first + k)) {
            found = heap.slots_of(first + k).made_key(first + k);
        }
        match found {
            // A slot the title never wrote (or wrote zeros into) is null on
            // the host, as on the console: a table may have such holes.
            None if read_record::<3>(heap.handle(first + k)) == [0; 3] => {}
            None => {
                // 12-20 (ringtwins). Said apart: main heap or ring table, and the
                // view kind and reason the slot was left for.
                note_hole(first >= heap.count, heap.slots_of(first + k).hole(first + k));
                return Err(TableWhy::Hole(k));
            }
            Some(key) if key == record_key(heap.handle(first + k)) => {}
            Some(_) => return Err(TableWhy::Stale(k)),
        }
    }
    // 12-20 (perf4). Found good: remembered with the change counts read before.
    if let Some(sig) = signature {
        JUDGED.with(|j| {
            let mut j = j.borrow_mut();
            if j.len() >= 16_384 {
                j.clear();
            }
            j.insert(judged_key, sig);
        });
    }
    // 12-20 (ring). A pool table is read from a copy in the ring.
    if first >= heap.count {
        return ring_table(&heap, side, first, count);
    }
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: side.gpu + u64::from(first) * u64::from(side.step) };
    Ok(Table { heap: side.heap.clone(), gpu, first, lease: None })
}

/// 12-20 (N5 step 4). The table at the title's handle `handle`, for a program
/// that reads it with an index it computes: no slot is looked at, since which
/// slots it reads is not known before it runs (the title's root signature
/// gives no count of a table's descriptors, so there is no declared range to
/// check instead). The shader clamps the index to the host heap, so a bad one
/// reads a null view and never memory outside the heap.
///
/// What this trusts is that the host heap's slot is the view the title has
/// there. It is not, for a slot that is
/// - a hole: the title wrote a view this layer left to the old path (a buffer
///   outside native memory, a texture with no host copy yet), null in the host
///   heap, so the read finds zeros where the title meant data;
/// - written by the title without a call this layer sees (bytes copied or
///   cleared in the heap's memory, a slot freed and reused): the host
///   descriptor stays the earlier view;
/// - the view of a host texture that was replaced since (the slot holds the
///   earlier texture alive).
/// Each draw bound this way adds the heap's holes to a count per frame
/// ([`take_trust`]); the second and third cases cannot be seen from here.
pub(crate) fn trusted(handle: u64) -> Result<Table, TableWhy> {
    let (heap, first) = find(handle).ok_or(TableWhy::NoHeap)?;
    if !heap.unbound || !heap.visible || heap.kind > 1 || heap.handle(first) != handle {
        return Err(TableWhy::NoHeap);
    }
    let side = heap.side().ok_or(TableWhy::NoHeap)?;
    // 12-20 (ring). A pool table is copied into the ring as the title's fill
    // wrote it, as many slots as it has (the fill's layout is where that is
    // known; a table made some other way has none, so it is not bound). A read
    // past them finds what lies next in the ring, never memory outside the heap.
    if first >= heap.count {
        let len = heap.extent(first).min(heap.limit().saturating_sub(first));
        if len == 0 {
            return Err(TableWhy::NoHeap);
        }
        if let Some(result) = cached_table(&heap, side, first, len) {
            return result;
        }
        return ring_table(&heap, side, first, len);
    }
    // 12-20 (retry). Holes left for want of native memory are tried again, once
    // a frame, before they are counted as holes.
    heap.retry_bind(None);
    HOLES.fetch_add(u64::from(heap.slots.holes()), Relaxed);
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: side.gpu + u64::from(first) * u64::from(side.step) };
    Ok(Table { heap: side.heap.clone(), gpu, first, lease: None })
}

/// 12-20 (twins). For a draw whose program reads alternate views through the
/// table at `handle`: with a `count` (a table with a span), the offset of the
/// first slot of the table that holds a buffer view with no alternate view
/// (the shader would read null there); with none (a table trusted for a
/// computed index), how many slots of its heap do, trust being refused while
/// there are any. None where all is well, and for a handle in no heap of ours
/// (`table` and `trusted` say so).
pub(crate) fn twinless(handle: u64, count: Option<u32>) -> Option<TableWhy> {
    let (heap, first) = find(handle)?;
    heap.twinless(first, count).map(TableWhy::NoTwin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(key: u64) -> Slot<u32> {
        Slot { key, what: What::Shader(View::Shader(0, None)), keep: Some(7), cbv_word: 0 }
    }

    #[test]
    fn native_dump_includes_the_constant_and_preserves_small_tables() {
        for n in [0, 1, 9, 24, 25, 48] {
            assert!(dump_offsets(n).eq(0..n));
        }
        for n in [102, 179] {
            assert!(dump_offsets(n).eq((0..24).chain(n - 24..n)));
        }
        assert!(dump_offsets(u32::MAX).eq(0..24));
    }

    #[test]
    fn native_trace_waits_for_overlapping_indirect_reads_and_prefers_the_argument_uav() {
        let at = 0x163edd290;
        assert_eq!(overlap_copy(&mut [], at, 16), None);
        let mut writes = [
            TracedWrite { address: at, len: 0x780, copy: 1, reads: 0 },
            TracedWrite { address: at - 0x100, len: 0x10000, copy: 2, reads: 0 },
        ];
        for _ in 0..48 {
            assert_eq!(overlap_copy(&mut writes, 0, 16), None);
        }
        assert_eq!(overlap_copy(&mut writes, at - 16, 16), Some(2));
        assert_eq!(overlap_copy(&mut writes, at + 0x780, 4), Some(2));
        assert_eq!(overlap_copy(&mut writes, at - 4, 8), Some(1));
        for _ in 1..8 {
            assert_eq!(overlap_copy(&mut writes, at + 119 * 16, 16), Some(1));
        }
        assert_eq!(overlap_copy(&mut writes, at, 16), None);
    }

    #[test]
    fn native_raw_ring_keeps_typed_output_raw_counter_and_constant_records_separate() {
        // Entries 3 and 4 of slotdump-022e, then a synthetic unaligned CBV.
        let uav = |words| What::Buffer(View::Unordered(0, 0, Some(words)));
        let typed = uav([42, 1, 0, 0, 16320, 0, 0, 0, 0, 32761]);
        let counter = uav([39, 1, 0, 0, 16, 0, 0, 0, 1, 32761]);
        let cbv = What::Buffer(View::Constant(0x100c, 64));
        let metas = [slot_meta(&typed, 0), slot_meta(&counter, 0), slot_meta(&cbv, 12 | NATIVE_RAW_CBV)];
        assert_eq!(metas, [larp_shader::emit::VIEW_INTEGER | 4, 1, 16]);
        let mut data = [0; 64];
        for shadowed in [false, true] {
            data.fill(0);
            let shifts = Shifts::new(None, data.as_mut_ptr(), 32, shadowed);
            let base = 16;
            let words = [0, 8 << 4, (12 | NATIVE_RAW_CBV) << 4].map(ring_word_raw);
            shifts.set_run(base + 3, &words, &metas);
            assert_eq!(shifts.peek(base + 3), Some((0, metas[0])));
            assert_eq!(shifts.peek(base + 4), Some((8, 1)));
            assert_eq!(shifts.peek(base + 5), Some((12 | NATIVE_RAW_CBV, 16)));
            assert_eq!(shifts.peek(1_507_140), None);
            assert_eq!(&data[19..22], &words);
            assert_eq!(&data[51..54], &metas);
        }
    }

    #[test]
    fn a_later_write_replaces_the_slot_and_a_left_view_clears_it() {
        let slots = Slots::<u32>::new();
        assert!(slots.get(5).is_none());
        slots.put(5, slot(1));
        slots.put(5, slot(2));
        assert_eq!(slots.get(5).map(|s| s.key), Some(2));
        // Slots that share a shard stay apart.
        slots.put(5 + SHARDS as u32, slot(3));
        assert_eq!(slots.get(5).map(|s| s.key), Some(2));
        assert!(slots.clear(5));
        assert!(!slots.clear(5));
        assert!(slots.get(5).is_none());
        assert_eq!(slots.get(5 + SHARDS as u32).map(|s| s.key), Some(3));
    }

    // 12-20 (step 4). The host heap's shape with and without the switch.
    #[test]
    fn an_unbound_heap_has_a_null_slot_and_an_alternate_region_within_the_ceiling() {
        // Off, the heaps are what they were: the title's first slots, up to the ceiling.
        assert_eq!(shape(0, true, 1_245_184, false), (VIEW_CAP, 0));
        assert_eq!(shape(1, true, 4096, false), (SAMPLER_CAP, 0));
        assert_eq!(shape(0, false, 50, false), (50, 0));
        let off = NativeHeap::build(0x7400_0000, 0, 50, true, false);
        assert_eq!((off.total(), off.heap_word(0), off.heap_word(1), off.heap_word(2)), (50, None, None, None));
        // On, a view heap holds its slots, a null one, the alternates, a null
        // one and the view of the shifts.
        assert_eq!(shape(0, true, 1000, true), (1000, 1000));
        let (held, alt) = shape(0, true, 1_245_184, true);
        assert_eq!((alt, held + 3 + alt), (ALT_MAX, VIEW_CAP));
        // Heaps the draws never bind keep their shape, and a sampler heap its slots.
        assert_eq!(shape(0, false, 1000, true), (1000, 0));
        assert_eq!(shape(1, true, 4096, true), (SAMPLER_CAP, 0));
        let samplers = NativeHeap::build(0x7410_0000, 1, 20, true, true);
        assert_eq!((samplers.total(), samplers.heap_word(0), samplers.heap_word(2)), (20, None, Some(19)));
    }

    // 12-20 (types). What a slot holds is one word, the one the old table of
    // strides holds: a structured view its stride, a texture, a target, a
    // sampler or an empty slot 0.
    #[test]
    fn a_slot_record_is_the_stride_word_of_a_buffer_view_and_zero_for_the_rest() {
        use larp_shader::emit::{SLOT_STRIDE_CBV, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS};
        // Words of a shader view of a buffer: format 0, dimension 1 (buffer),
        // mapping, alignment padding, first element (two words), count, stride, flags.
        let structured = [0, 1, 0, 0, 0, 0, 64, 16, 0, 0];
        let word = meta_word(&What::Buffer(View::Shader(0, Some(structured))));
        assert_eq!((word & VIEW_STRIDE_BITS, word & (VIEW_INTEGER | VIEW_SIGNED)), (16, 0));
        // The same view made as a shader or unordered view reads the same.
        assert_eq!(meta_word(&What::Shader(View::Shader(0, Some(structured)))), word);
        // A view of a texture (dimension 4, 2D) and a sampler hold no buffer.
        let texture = [0, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(meta_word(&What::Shader(View::Shader(0, Some(texture)))), 0);
        assert_eq!(meta_word(&What::Sampler(View::Sampler([0; 13]))), 0);
        // A constant view has the marker on a Radeon, as the old table has it.
        let cbv = meta_word(&What::Buffer(View::Constant(0x1000, 256)));
        assert_eq!(cbv, if larp_shader::emit::host_is_amd() { SLOT_STRIDE_CBV } else { 0 });
    }

    // 12-20 (types). The records follow the shifts in the same buffer, and a
    // write of one touches neither the shifts nor another slot's record.
    #[test]
    fn records_follow_the_shifts_and_are_written_per_slot() {
        let mut dwords = vec![0u32; 2 * 6];
        let table = Shifts::new(None, dwords.as_mut_ptr(), 6, false);
        table.set(2, (3 << 4) | 8);
        assert_eq!(table.set_meta(2, 16), 0);
        assert_eq!(table.set_meta(2, 4), 16, "the record it had comes back");
        assert_eq!(table.set_meta(6, 9), 0, "a slot past the table has no record");
        drop(table);
        // Slot 2's shift is dword 2, its record dword `len + 2`.
        assert_eq!((dwords[2], dwords[6 + 2]), ((3 << 4) | 8, 4));
        assert_eq!(dwords.iter().filter(|&&d| d != 0).count(), 2);
    }

    // 12-20 (perf). With a shadow, a word that does not change is not written to the
    // table's memory, and a run of words and records goes in as two blocks.
    #[test]
    fn a_shadowed_table_writes_only_what_changes_and_takes_runs() {
        let mut dwords = vec![0u32; 2 * 6];
        let base = dwords.as_mut_ptr();
        let table = Shifts::new(None, base, 6, true);
        table.set(2, 5);
        // SAFETY: inside `dwords`, which outlives the table; the poke stands for
        // a write by anything else, which the shadow cannot see.
        unsafe { base.add(2).write(99) };
        table.set(2, 5);
        // SAFETY: as above.
        assert_eq!(unsafe { base.add(2).read() }, 99, "the same word is not written again");
        table.set(2, 6);
        assert_eq!(unsafe { base.add(2).read() }, 6);
        assert_eq!(table.set_meta(3, 16), 0);
        assert_eq!(table.set_meta(3, 16), 16, "the shadow gives the record it had");
        assert_eq!(table.set_meta(3, 4), 16);
        // A run: slots 1..4's words, then their records; the slot past the table is left out.
        table.set_run(4, &[7, 8, 9], &[1, 2, 3]);
        assert_eq!(table.set_meta(5, 2), 2, "the run's records are in the shadow too");
        drop(table);
        assert_eq!(&dwords[4..6], &[7, 8]);
        assert_eq!(&dwords[6 + 4..], &[1, 2]);
        assert_eq!(dwords.iter().filter(|&&d| d != 0).count(), 6, "only the slots written are not zero");
    }

    // 12-20 (perf). A slot is "made for" a record only while it is native with that
    // record's key; a texture the title placed never is; a constant view written
    // again takes the new key and keeps its descriptor; only a slot with no entry is vacant.
    // 12-20 (perf3). A slot in the chunked range and one past it (hashed) keep and lose
    // their entries alike, at the chunks' edges too.
    #[test]
    fn slots_in_and_past_their_chunked_range_behave_alike() {
        let slots: Slots<()> = Slots::range(100, 200);
        for index in [100u32, 163, 164, 227, 299, 300, 5, 10_000] {
            assert!(slots.is_vacant(index));
            slots.leave(index, 3);
            assert_eq!(slots.hole(index), Some(3), "slot {index}");
            assert!(!slots.is_vacant(index) && !slots.has(index));
            assert!(!slots.clear(index));
            assert!(slots.is_vacant(index) && slots.hole(index).is_none());
        }
        assert_eq!(slots.holes(), 0);
        // An empty range takes every index in the shards.
        let none: Slots<()> = Slots::range(7, 0);
        none.leave(7, 2);
        assert_eq!((none.hole(7), none.holes()), (Some(2), 1));
    }

    // 12-20 (perf4). A table's signature moves when a slot of a chunk under it changes,
    // not for a slot of another chunk; a span outside the chunks has none.
    #[test]
    fn a_span_signature_changes_with_the_slots_of_its_chunks_only() {
        let slots: Slots<()> = Slots::range(0, 256);
        let before = slots.span_signature(10, 100).expect("inside the chunks");
        assert_eq!(slots.span_signature(10, 100), Some(before));
        slots.leave(200, 1); // chunk 3: not under slots 10..110 (chunks 0 and 1)
        assert_eq!(slots.span_signature(10, 100), Some(before));
        slots.leave(70, 1);
        let after = slots.span_signature(10, 100).unwrap();
        assert_ne!(after, before);
        assert!(!slots.clear(70));
        assert_ne!(slots.span_signature(10, 100), Some(after));
        assert_eq!((slots.span_signature(250, 10), slots.span_signature(0, 0)), (None, None));
    }

    #[test]
    fn a_made_slot_is_skipped_only_for_the_record_it_was_made_for() {
        let slots: Slots<()> = Slots::new();
        let sampler = || What::Sampler(View::Sampler([0; 13]));
        slots.put(7, Slot { key: 11, what: sampler(), cbv_word: 0, keep: None });
        assert!(slots.made_for(7, 11));
        assert!(!slots.made_for(7, 12), "another generation is another view");
        assert!(!slots.made_for(8, 11), "a slot with no entry is not made");
        slots.put(9, Slot { key: 11, what: What::Shader(View::Placed(false, [0; 14], [0; 16])), cbv_word: 0, keep: None });
        assert!(!slots.made_for(9, 11), "a placed texture follows the registry, not the record");
        slots.leave(10, 3);
        assert!(!slots.made_for(10, 0), "a hole is made again, by a retry or a later fill");
        assert_eq!((slots.is_vacant(7), slots.is_vacant(8), slots.is_vacant(10)), (false, true, false));
        slots.clear(7);
        assert!(slots.is_vacant(7) && !slots.made_for(7, 11));

        let cbv = What::Buffer(View::Constant(0x4000, 64));
        slots.put(20, Slot { key: 1, what: cbv.clone(), cbv_word: NATIVE_RAW_CBV | 8, keep: None });
        assert_eq!(slots.reuse_constant(20, 2, 0x4000, 64), Some(NATIVE_RAW_CBV | 8), "the same view again: its word stays");
        assert!(slots.made_for(20, 2) && !slots.made_for(20, 1), "the slot is the new record's now");
        assert_eq!(slots.reuse_constant(20, 3, 0x4000, 128), None, "another size is another view");
        assert_eq!(slots.reuse_constant(20, 3, 0x4100, 64), None, "another place is another view");
        assert!(slots.made_for(20, 2), "a refused reuse changes nothing");
        assert_eq!(slots.reuse_constant(21, 3, 0x4000, 64), None, "a slot with no entry has none to reuse");
        assert_eq!(slots.reuse_constant(10, 3, 0x4000, 64), None, "a hole has none to reuse");
    }

    // 12-20 (perf). Timers count their own time only, so the kinds add up.
    #[test]
    fn a_timer_inside_another_is_not_counted_twice() {
        NANOS.iter().for_each(|n| n.store(0, Relaxed));
        let wall = std::time::Instant::now();
        let outer = Timer::running(T_COPY);
        std::thread::sleep(std::time::Duration::from_millis(6));
        let inner = Timer::running(T_RING);
        std::thread::sleep(std::time::Duration::from_millis(12));
        drop(inner);
        drop(outer);
        let wall = wall.elapsed().as_nanos() as u64;
        let (copy, ring) = (NANOS[T_COPY].load(Relaxed), NANOS[T_RING].load(Relaxed));
        assert!(ring >= 12_000_000, "the inner timer has its own time: {ring}");
        assert!(copy >= 6_000_000, "the outer one has its own: {copy}");
        assert!(copy + ring <= wall, "the outer one has not the inner's: {copy} + {ring} over {wall}");
        let text = timer_text(2.0);
        assert!(text.contains("ring copies") && text.contains("ms in all"), "{text}");
        assert!(NANOS.iter().all(|n| n.load(Relaxed) == 0), "reading zeroes them");
    }

    // 12-20 (types). A heap counts the slots that hold a record: one that
    // starts or stops holding one, not one that only changes it.
    #[test]
    fn slots_with_a_record_are_counted() {
        let heap = NativeHeap::build(0x7430_0000, 0, 100, true, true);
        // (the record it had, the record it has)
        heap.note_meta(0, 16);
        assert_eq!(heap.metas(), 1);
        heap.note_meta(16, 4);
        assert_eq!(heap.metas(), 1, "a change of record is no new slot");
        heap.note_meta(4, 0);
        heap.note_meta(0, 0);
        assert_eq!(heap.metas(), 0, "a slot with none is not counted, and the count stops at 0");
        heap.note_meta(0, 8);
        heap.note_meta(8, 8);
        assert_eq!(heap.metas(), 1);
    }

    // 12-20 (types). The shader finds the tables by the heap's word 3 and a
    // record by `limit + 1 + slot`: the last slot's record is the buffer's last dword.
    #[test]
    fn the_view_of_the_tables_is_asked_by_word_three() {
        let heap = NativeHeap::build(0x7440_0000, 0, 1000, true, true);
        assert_eq!(heap.heap_word(3), Some(heap.shift_slot()));
        let limit = heap.heap_word(0).unwrap();
        let len = limit + 1;
        assert_eq!(limit + 1 + limit, 2 * len - 1);
        // A heap with no alternate region has no tables, so no word.
        assert_eq!(NativeHeap::build(0x7450_0000, 0, 50, true, false).heap_word(3), None);
        assert_eq!(NativeHeap::build(0x7460_0000, 1, 20, true, true).heap_word(3), None);
    }

    // 12-20 (step 4). What the shader does with the words, as it does it: a
    // computed slot is the smaller of it and the limit (the null slot at the
    // limit), an alternate is where the per-slot table says for that slot (the
    // dword after the title's slots is 0, so a clamped index finds the null
    // slot). Never past the host heap, whatever the index (12-20, twins).
    #[test]
    fn a_computed_index_reads_a_slot_or_a_null_one_and_never_past_the_heap() {
        let heap = NativeHeap::build(0x7420_0000, 0, 1000, true, true);
        let (limit, alt) = (heap.heap_word(0).unwrap(), heap.heap_word(1).unwrap());
        assert_eq!((limit, alt, heap.total()), (1000, 1000, 2003));
        // The view of the shifts is the last slot, past the null one that ends the alternates.
        assert_eq!(heap.shift_slot(), heap.total() - 1);
        assert_eq!(heap.shift_slot(), limit + alt + 2);
        // The per-slot table: a dword for each title slot (a slot with a twin has
        // its place from 1 in bits 4 up), and the one after them 0.
        let mut table = vec![0u32; limit as usize + 1];
        table[7] = (3 << 4) | 8;
        table[999] = alt << 4;
        for index in [0u32, 1, 7, 999, 1000, 1001, 123_456, u32::MAX] {
            let slot = index.min(limit);
            let twin = limit + (table[slot as usize] >> 4);
            assert!(slot < heap.total() && twin < heap.shift_slot(), "{index}");
            assert_eq!(slot == limit, index >= limit, "the null slot answers an index past the title's slots");
            assert_eq!(twin == limit, !matches!(index, 7 | 999), "the null slot before the alternates answers a slot with no alternate");
        }
        // The first and the last place of the region lie inside it, before the null slot that ends it.
        assert_eq!((limit + 1, limit + alt + 1), (heap.span() + 1, heap.shift_slot() - 1));
    }

    #[test]
    fn holes_are_the_slots_the_title_wrote_that_are_not_native() {
        let slots = Slots::<u32>::new();
        assert_eq!(slots.holes(), 0);
        slots.leave(3, 7);
        slots.leave(3, 8);
        slots.leave(4, 0);
        assert_eq!((slots.holes(), slots.is_left(3), slots.get(3).is_none()), (2, true, true));
        // A hole keeps the reason it was left for (the last said).
        assert_eq!((slots.hole(3), slots.hole(4), slots.hole(5)), (Some(8), Some(0), None));
        // Made natively later, the slot is no hole. Clearing a hole is not clearing a native slot.
        slots.put(3, slot(1));
        assert_eq!((slots.holes(), slots.is_left(3)), (1, false));
        assert!(slots.clear(3));
        assert!(!slots.clear(4));
        assert_eq!(slots.holes(), 0);
    }

    // 12-20 (twins). Places of the compact region go to the slots that hold a
    // buffer view, whatever the slot's number, and come back when it stops.
    #[test]
    fn twin_places_go_to_any_slot_in_turn_and_come_back_when_it_lets_go() {
        // Ten slots, two places: a slot far past the number of places gets one.
        let twins = Twins::new(10, 2);
        assert_eq!(twins.give(9), Some(1));
        assert_eq!(twins.give(9), Some(1), "the same slot keeps its place");
        assert_eq!(twins.give(4), Some(2));
        assert_eq!((twins.field(9), twins.field(4), twins.field(0)), (1, 2, 0));
        assert_eq!(twins.use_of(), (2, 2, 2));
        // Full: the slot is marked as a buffer view with no twin, once.
        assert!(!twins.can_give(0));
        assert_eq!((twins.give(0), twins.give(0)), (None, None));
        assert_eq!((twins.is_lacking(0), twins.lacking()), (true, 1));
        // A slot the table does not hold gets nothing and no mark.
        assert_eq!((twins.give(10), twins.lacking()), (None, 1));
        // A slot lets go: its place is free for the one that lacks, the mark goes.
        assert_eq!(twins.clear(9), Some(1));
        assert_eq!((twins.field(9), twins.use_of()), (0, (1, 2, 2)));
        assert!(twins.can_give(0));
        assert_eq!(twins.give(0), Some(1));
        assert_eq!((twins.lacking(), twins.use_of()), (0, (2, 2, 2)));
        // A twin the host could not make: no twin, marked, the place freed.
        assert_eq!(twins.lack(4), Some(2));
        assert_eq!((twins.field(4), twins.is_lacking(4), twins.lacking(), twins.use_of().0), (0, true, 1, 1));
        assert_eq!(twins.lack(4), None);
        assert_eq!(twins.lacking(), 1);
        // Letting go of a marked slot clears the mark and frees nothing.
        assert_eq!(twins.clear(4), None);
        assert_eq!((twins.lacking(), twins.clear(4)), (0, None));
        assert_eq!(twins.use_of(), (1, 2, 2));
    }

    #[test]
    fn a_table_of_slots_reports_the_first_without_a_twin() {
        let twins = Twins::new(8, 1);
        assert_eq!(twins.give(2), Some(1));
        assert_eq!(twins.first_lacking(0, 8), None);
        assert_eq!(twins.give(5), None);
        assert_eq!(twins.give(6), None);
        assert_eq!((twins.first_lacking(0, 8), twins.first_lacking(3, 4), twins.first_lacking(6, 2), twins.first_lacking(0, 5)), (Some(5), Some(2), Some(0), None));
        // Past the end of the table is nothing.
        assert_eq!(twins.first_lacking(7, 100), None);
        assert_eq!(twins.first_lacking(u32::MAX, 5), None);
        // A heap with no region holds nothing.
        let none = Twins::new(8, 0);
        assert_eq!((none.give(1), none.can_give(1), none.lacking()), (None, false, 0));
    }

    #[test]
    fn a_heap_asks_for_twins_only_with_the_region() {
        let heap = NativeHeap::build(0x7580_0000, 0, 100, true, true);
        assert_eq!(heap.twinless(0, Some(100)), None);
        assert_eq!(heap.twinless(0, None), None);
        // Fill the whole region from the far end of the heap (slot 99 first), then one more.
        for k in 0..100 {
            assert!(heap.twins.give(99 - k).is_some());
        }
        assert_eq!(heap.twins.use_of(), (100, 100, 100));
        // A heap built with fewer places than slots: the slots past them lack a twin.
        let tight = Twins::new(100, 40);
        for k in 0..100 {
            tight.give(k);
        }
        assert_eq!(tight.lacking(), 60);
        assert_eq!(tight.first_lacking(30, 20), Some(10));
        // Off: the heap has no region and is never asked.
        let off = NativeHeap::build(0x7590_0000, 0, 100, true, false);
        assert_eq!((off.twinless(0, Some(100)), off.twinless(0, None)), (None, None));
    }

    #[test]
    fn a_raw_twin_covers_whole_dwords_of_the_same_bytes() {
        // On 16 bytes: the view's own bytes, no shift.
        assert_eq!(raw_from(32, 128, 4096, false), Ok(Some((8, 32, 0))));
        // 12-20 (step 3). Off 16 bytes it begins at or below, and says by how much
        // (a view of 12-byte elements at its element 5 is at byte 60: the raw view
        // begins at 48, 12 bytes early, and has 9 dwords for the 6 of the view).
        assert_eq!(raw_from(60, 24, 4096, false), Ok(Some((12, 9, 12))));
        assert_eq!(raw_from(20, 8, 4096, false), Ok(Some((4, 3, 4))));
        // Whole dwords on a dword only.
        assert_eq!(raw_from(2, 8, 4096, false), Err(Why::Misfit));
        assert_eq!(raw_from(0, 6, 4096, false), Err(Why::Misfit));
        assert_eq!(raw_from(0, 0, 4096, false), Err(Why::Misfit));
        // Up to the end of the buffer, not past it (the early bytes count).
        assert_eq!(raw_from(4088, 8, 4096, false), Ok(Some((1020, 4, 8))));
        assert_eq!(raw_from(4080, 16, 4096, false), Ok(Some((1020, 4, 0))));
        assert_eq!(raw_from(4084, 16, 4096, false), Err(Why::Misfit));
    }

    // 12-20 (grid). With the switch the end of a view need not be on a dword, a
    // view past its buffer is cut, and one with no byte in the buffer is None;
    // the same answers as off wherever off had one.
    #[test]
    fn with_grid_a_twin_takes_the_dword_of_the_last_byte_and_stops_at_the_buffer() {
        // The same as off where off answered.
        assert_eq!(raw_from(60, 24, 4096, true), raw_from(60, 24, 4096, false));
        assert_eq!(raw_from(4088, 8, 4096, true), Ok(Some((1020, 4, 8))));
        // A view of 6 bytes at 4 (three 2-byte elements): its bytes are in dwords 1 and
        // 2, and the raw view begins on the 16 bytes at 0 (shift 4), so it has 3.
        assert_eq!(raw_from(4, 6, 4096, true), Ok(Some((0, 3, 4))));
        // A view that passes the end is cut at the last whole dword of the buffer.
        assert_eq!(raw_from(4084, 16, 4096, true), Ok(Some((1020, 4, 4))));
        assert_eq!(raw_from(4080, 64, 4096, true), Ok(Some((1020, 4, 0))));
        // Nothing of it in the buffer, or nothing at all: None, which reads zeros.
        assert_eq!(raw_from(4096, 16, 4096, true), Ok(None));
        assert_eq!(raw_from(8192, 4, 4096, true), Ok(None));
        assert_eq!(raw_from(16, 0, 4096, true), Ok(None));
        // The start must still be on a dword.
        assert_eq!(raw_from(2, 8, 4096, true), Err(Why::Misfit));
    }

    // 12-20 (grid). A whole heap's count of slots with no twin says which kind of
    // view the first of them holds (the slot's own row), and follows the slots as
    // they get a twin or stop holding the view.
    #[test]
    fn the_slots_with_no_twin_are_found_by_index_as_they_come_and_go() {
        let twins = Twins::new(8, 1);
        assert_eq!(twins.first_lacking_slot(), None);
        assert!(twins.give(5).is_some());
        // The one place is taken: the next two have none.
        assert_eq!(twins.give(6), None);
        assert_eq!(twins.give(2), None);
        assert_eq!(twins.first_lacking_slot(), Some(2));
        assert_eq!(twins.lacking(), 2);
        twins.clear(2);
        assert_eq!(twins.first_lacking_slot(), Some(6));
        // A slot that lost its place is marked; one that gets a place is not.
        assert_eq!(twins.lack(5), Some(1));
        assert_eq!(twins.first_lacking_slot(), Some(5));
        assert_eq!(twins.give(6), Some(1));
        assert_eq!(twins.first_lacking_slot(), Some(5));
        twins.clear(5);
        assert_eq!(twins.first_lacking_slot(), None);
        assert_eq!(twins.lacking(), 0);
    }

    // 12-20 (grid). Without the switch no card copy is made again; the checks only
    // ask about a buffer view in a title slot, and constant views never.
    #[test]
    fn a_card_copy_of_a_buffer_view_is_judged_by_the_heap_it_lands_in() {
        let buffer = What::Buffer(View::Shader(0, None));
        let constant = What::Buffer(View::Constant(0x1000, 256));
        let heap = NativeHeap::build(0x7470_0000, 0, 50, true, true);
        // Off (the test process does not set the switch), nothing is remade.
        assert!(!heap.primary_unsafe(3, &buffer));
        assert!(!heap.primary_unsafe(3, &constant));
        assert!(!heap.primary_unsafe(60, &buffer), "past the title's slots");
        // The record of a slot with no twin is what a remake looks at.
        assert!(heap.twins.lack(3).is_none());
        assert!(heap.twins.is_lacking(3));
        assert!(!heap.twins.is_lacking(4));
    }

    #[test]
    fn what_is_not_made_as_written_is_told_by_cause() {
        let unknown = DXGI_FORMAT_UNKNOWN;
        assert_eq!(fit_cause(unknown, false, 5, 12, false), Fit::GridStructured);
        assert_eq!(fit_cause(unknown, true, 5, 3000, false), Fit::Stride);
        assert_eq!(fit_cause(unknown, true, 5, 12, false), Fit::Range);
        assert_eq!(fit_cause(DXGI_FORMAT_R32_TYPELESS, true, 5, 0, true), Fit::Start16);
        assert_eq!(fit_cause(DXGI_FORMAT_R32_TYPELESS, false, 5, 0, true), Fit::GridRaw);
        assert_eq!(fit_cause(DXGI_FORMAT_R8G8B8A8_UNORM, false, 5, 0, false), Fit::GridTyped);
        assert_eq!(fit_cause(DXGI_FORMAT_R8G8B8A8_UNORM, true, 5, 0, false), Fit::Typed);
        let counts = Counts::new();
        counts.fits[Fit::Counter as usize].fetch_add(2, Relaxed);
        counts.fill_left(Kind::Cbv as usize, Why::Constant);
        counts.copy_left(NO_RECORD, Why::NoResource);
        counts.spot(Spot::PoolTables, 3);
        let (fills, left, fits, spots) = counts.take_more();
        assert_eq!(
            (fits[Fit::Counter as usize], fills[Kind::Cbv as usize][Why::Constant as usize], left[NO_RECORD][Why::NoResource as usize], spots[Spot::PoolTables as usize]),
            (2, 1, 1, 3)
        );
        assert_eq!(counts.take_more().0.iter().flatten().sum::<u64>(), 0);
        assert!(left_text(&left, 1.0).contains("no view record"));
        assert_eq!(left_text(&[[0; WHYS]; ROWS], 1.0), "none");
    }

    #[test]
    fn a_hole_keeps_its_row_and_reason() {
        for row in 0..ROWS {
            for why in [Why::Buffer, Why::NoHostTexture, Why::Constant, Why::Misfit] {
                assert_eq!(hole_of(hole_code(row, why)), (row, why));
            }
        }
        assert_eq!(row_of(&What::Buffer(View::Constant(0x1000, 256))), Kind::Cbv as usize);
        assert_eq!(row_of(&What::Buffer(View::Shader(0, None))), Kind::Srv as usize);
    }

    #[test]
    fn a_table_on_trust_needs_a_heap_made_with_the_switch_on() {
        assert_eq!(trusted(0x7430_0000).err(), Some(TableWhy::NoHeap));
        // The heaps made while the switch is off are not trusted.
        register(0x7440_0000, 0, 4, true);
        assert_eq!(trusted(0x7440_0000).err(), Some(TableWhy::NoHeap));
        forget(0x7440_0000);
    }

    #[test]
    fn only_slots_left_outside_native_memory_or_without_a_host_texture_are_kept_for_a_retry() {
        let heap = NativeHeap::build(0x7710_0000, 0, 16, false, false);
        let outside = hole_code(Kind::Srv as usize, Why::Outside);
        heap.drop_slot(3, Some(outside));
        heap.drop_slot(4, Some(hole_code(Kind::Srv as usize, Why::NoHostTexture)));
        heap.drop_slot(5, Some(outside));
        heap.drop_slot(7, Some(hole_code(Kind::Srv as usize, Why::Refused)));
        assert_eq!(heap.left_count(), 3);
        heap.drop_slot(4, Some(hole_code(Kind::Srv as usize, Why::Placed)));
        assert_eq!(heap.left_count(), 2);
        // Left for another reason now, or made, or not a hole at all: not kept.
        heap.drop_slot(3, Some(hole_code(Kind::Srv as usize, Why::Refused)));
        heap.store(5, slot_r(9));
        assert_eq!(heap.left_count(), 0);
        // A slot of the pool is never kept: each fill writes it again.
        heap.drop_slot(40, Some(outside));
        assert_eq!(heap.left_count(), 0);
        heap.drop_slot(6, Some(outside));
        heap.drop_slot(6, None);
        assert_eq!(heap.left_count(), 0);
    }

    #[test]
    fn a_retry_looks_only_at_buffers_in_what_grew() {
        assert!(in_ranges(0x1000, None));
        assert!(in_ranges(0x1000, Some(&[(0x800, 0x1001)])));
        assert!(!in_ranges(0x1001, Some(&[(0x800, 0x1001)])));
        assert!(!in_ranges(0x1000, Some(&[])));
        assert_eq!(view_base(&View::Constant(0x4000, 64)), Some(0x4000));
        assert_eq!(view_base(&View::Sampler([0; 13])), None);
    }

    #[test]
    fn a_retry_with_no_record_forgets_the_slot_and_counts_nothing() {
        // Real memory for the title's records (32 bytes a view slot), all zeros.
        let records = vec![0u64; 16 * 4];
        let heap = NativeHeap::build(records.as_ptr() as u64, 0, 16, false, false);
        heap.drop_slot(2, Some(hole_code(Kind::Srv as usize, Why::Outside)));
        // The title's record there is not a view (zeros).
        assert_eq!(heap.retry(Ask::Draw), 0);
        assert_eq!(heap.left_count(), 0);
        assert!(heap.slots.is_left(2));
    }

    #[test]
    fn a_texture_slot_with_no_record_is_forgotten_by_the_texture_retry_too() {
        let records = vec![0u64; 16 * 4];
        let heap = NativeHeap::build(records.as_ptr() as u64, 0, 16, false, false);
        heap.drop_slot(2, Some(hole_code(Kind::Srv as usize, Why::NoHostTexture)));
        heap.drop_slot(3, Some(hole_code(Kind::Srv as usize, Why::NoHostTexture)));
        assert_eq!(heap.left_count(), 2);
        assert_eq!(heap.retry(Ask::Textures(&[0x5000])), 0);
        assert_eq!(heap.left_count(), 0);
        assert!(heap.slots.is_left(2));
    }

    #[test]
    fn a_texture_view_names_its_texture_and_other_views_name_none() {
        assert_eq!(texture_named(&View::Shader(0x6000, None)), Some(0x6000));
        assert_eq!(texture_named(&View::Shader(0, None)), None);
        assert_eq!(texture_named(&View::Constant(0x4000, 64)), None);
        assert_eq!(texture_named(&View::Sampler([0; 13])), None);
    }

    #[test]
    fn the_two_kept_reasons_have_their_own_counts() {
        assert!(kept_why(Why::Outside) && kept_why(Why::NoHostTexture));
        assert!(!kept_why(Why::Refused) && !kept_why(Why::Buffer) && !kept_why(Why::Native));
        assert_eq!((ALL_TRIED[Why::Outside as usize], ALL_MADE[Why::Outside as usize]), (3, 4));
        assert_eq!((ALL_TRIED[Why::NoHostTexture as usize], ALL_MADE[Why::NoHostTexture as usize]), (5, 6));
    }

    #[test]
    fn a_texture_that_got_its_host_copy_is_noted_only_with_the_switch() {
        // Off in a test run (no LARP_NATIVE_RETRY): nothing is kept, so nothing grows.
        if !retry_enabled() {
            let before = TEXTURES_MADE.lock().unwrap().len();
            texture_grew(0x7000);
            assert_eq!(TEXTURES_MADE.lock().unwrap().len(), before);
        }
    }

    #[test]
    fn the_retry_line_says_off_and_says_zeros() {
        let off = retry_line_text(300, false, &[0; 7], 0);
        assert!(off.contains("OFF") && off.contains("LARP_NATIVE_RETRY=1"));
        let zero = retry_line_text(600, true, &[0; 7], 0);
        assert!(zero.contains("grew 0") && zero.contains("tried 0, made 0") && zero.contains("kept for a retry now 0"));
        let some = retry_line_text(900, true, &[3, 4, 5, 50, 40, 20, 10], 10);
        assert!(some.contains("grew 3") && some.contains("hole 4") && some.contains("host copy 5"));
        assert!(some.contains("tried 50, made 40") && some.contains("tried 20, made 10") && some.contains("now 10"));
        assert!(some.contains("no host texture yet"));
    }

    #[test]
    fn a_slot_left_outside_is_kept_and_counted_in_the_totals_when_retried() {
        // The record is zeros, so the retry forgets the slot; the try is not counted.
        let records = vec![0u64; 16 * 4];
        let heap = NativeHeap::build(records.as_ptr() as u64, 0, 16, false, false);
        let before = RETRY_ALL[3].load(Relaxed);
        heap.drop_slot(1, Some(hole_code(Kind::Srv as usize, Why::Outside)));
        assert_eq!(heap.left_count(), 1);
        assert_eq!(heap.retry(Ask::Memory(Some(&[(0, 1)]))), 0);
        assert!(RETRY_ALL[3].load(Relaxed) >= before);
        assert_eq!(heap.left_count(), 0);
    }

    #[test]
    fn the_retry_reasons_are_counted_by_the_old_reasons() {
        assert_eq!(RETRY_LEFT.len(), WHYS);
        assert_eq!(RETRY_PASSES.len(), 3);
        assert_eq!(RETRIED.len(), WHYS);
        assert_eq!(RETRY_MADE.len(), WHYS);
    }

    #[test]
    fn runs_are_the_consecutive_native_slots() {
        assert_eq!(runs(&[]), vec![]);
        assert_eq!(runs(&[false, false]), vec![]);
        assert_eq!(runs(&[true, true, false, true, false, true, true, true]), vec![(0, 2), (3, 1), (5, 3)]);
    }

    #[test]
    fn heaps_are_found_by_address_and_forgotten() {
        // View heaps are 32 bytes a slot, sampler heaps 16.
        register(0x7000_0000, 0, 10, false);
        register(0x7100_0000, 1, 4, true);
        let (heap, i) = find(0x7000_0000 + 32 * 9).expect("last slot of the view heap");
        assert_eq!((heap.start, i), (0x7000_0000, 9));
        assert!(find(0x7000_0000 + 32 * 10).is_none());
        assert_eq!(find(0x7100_0000 + 16 * 3).map(|(_, i)| i), Some(3));
        // 12-20. Refuse interior handles and spans past the last slot before touching D3D12.
        assert!(matches!(table(heap.start, 1), Err(TableWhy::NoHeap)));
        let (visible, _) = find(0x7100_0000).unwrap();
        assert!(matches!(table(visible.handle(1) + 1, 1), Err(TableWhy::NoHeap)));
        assert!(matches!(table(visible.handle(3), 2), Err(TableWhy::NoHeap)));
        assert!(matches!(table(visible.handle(3), u32::MAX), Err(TableWhy::NoHeap)));
        // Registering a heap again at an address replaces the old one.
        register(0x7000_0000, 0, 2, false);
        assert!(find(0x7000_0000 + 32 * 9).is_none());
        forget(0x7000_0000);
        forget(0x7100_0000);
        assert!(find(0x7000_0000).is_none());
        assert!(find(0x7100_0000).is_none());
    }

    #[test]
    fn cbv_raw_slot_covers_exactly_the_requested_end_and_keeps_the_shift() {
        for offset in (4..256u64).step_by(4) {
            let end = offset + 48;
            let (first, dwords, word) = raw_constant(offset, 48, (end, D3D12_RESOURCE_FLAG_NONE)).unwrap();
            assert_eq!(first % 4, 0);
            assert_eq!(first * 4 + u64::from(word & 12), offset);
            assert_eq!((first + u64::from(dwords)) * 4, end);
            assert_eq!(word & !12, NATIVE_RAW_CBV);
            let staged = word << 4;
            assert_eq!(staged & (STAGED_TWIN | STAGED_NONE), 0);
            assert_eq!(ring_word(staged, 37), word);
        }
        assert_eq!(raw_constant(16, 65536, (65552, D3D12_RESOURCE_FLAG_NONE)), Ok((4, 16384, NATIVE_RAW_CBV)));
        for (offset, size) in [(2, 16), (4, 6), (4, 0), (4, 65540), (65532, 8)] {
            assert_eq!(raw_constant(offset, size, (65536, D3D12_RESOURCE_FLAG_NONE)), Err(Why::Constant));
        }
        assert_eq!(raw_constant(16, 48, (64, D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)), Err(Why::Constant));
    }

    #[test]
    fn cbv_raw_word_follows_a_copy_and_clears_on_replacement() {
        let slots = Slots::new();
        let what = What::Buffer(View::Constant(60, 48));
        let word = NATIVE_RAW_CBV | 12;
        slots.put(1, Slot { key: 1, what: what.clone(), keep: None::<u32>, cbv_word: word });
        slots.put(2, slots.get(1).unwrap());
        slots.put(1, slot(2));
        assert_eq!(slots.get(1).unwrap().cbv_word, 0);
        let copy = slots.get(2).unwrap();
        assert_eq!(copy.cbv_word, word);
        assert_eq!(slot_meta(&copy.what, copy.cbv_word), 16);
        assert_eq!(slot_meta(&what, 0), meta_word(&what));
        assert_eq!(ring_word(0, 37), 0);
        assert_eq!(ring_word(STAGED_NONE, 37), 0);
        assert_eq!(ring_word(STAGED_TWIN | 12, 37), (37 << 4) | 12);
    }

    #[test]
    fn cbv_raw_and_refused_counts_drain_separately_for_the_same_pair() {
        let callers = CbvCallers::new(1000..2000, &[(20, 2)]);
        let stack = [1020, 0, 1080];
        for raw in [true, false, true] {
            callers.count(CbvReturn(stack.as_ptr()), raw);
        }
        let pair = 20 | (80_u64 << 32);
        assert_eq!(callers.take(true), [(pair, 2)]);
        assert!(callers.take(true).is_empty());
        assert_eq!(callers.take(false), [(pair, 1)]);
        assert!(callers.take(false).is_empty());
    }

    #[test]
    fn cbv_refusals_are_relative_to_the_image_and_drained_each_report() {
        let callers = CbvCallers::new(1000..2000, &[]);
        for caller in [1030, 1040, 1030, 999, 2000, 0] {
            callers.count(CbvReturn(&caller), false);
        }
        assert_eq!(callers.take(false), [(0, 3), (30, 2), (40, 1)]);
        assert!(callers.take(false).is_empty());
        callers.count(CbvReturn(&1040), false);
        assert_eq!(callers.take(false), [(40, 1)]);
    }

    #[test]
    fn cbv_shared_calls_retain_the_device_and_binding_returns() {
        let callers = CbvCallers::new(1000..2000, &[(20, 3), (60, 2)]);
        let stack = [1020, 0, 0, 1060, 0, 1080];
        assert_eq!(callers.key(CbvReturn(stack.as_ptr())), 20 | (80_u64 << 32));
        let shorter = [1020, 0, 0, 1040];
        assert_eq!(callers.key(CbvReturn(shorter.as_ptr())), 20 | (40_u64 << 32));
        assert_eq!(callers.key(CbvReturn(&1010)), 10);
        assert_eq!(callers.key(CbvReturn(std::ptr::null())), 0);
    }

    #[test]
    fn cbv_callers_share_slots_across_threads_and_keep_overflow() {
        let callers = CbvCallers::new(1000..2000, &[]);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for caller in 1001..=1001 + callers.places.len() {
                        callers.count(CbvReturn(&caller), false);
                    }
                });
            }
        });
        let mut places = callers.take(false);
        places.sort_unstable();
        assert_eq!(places, (0..=callers.places.len() as u64).map(|i| (i, 4)).collect::<Vec<_>>());
    }

    #[test]
    fn views_are_counted_by_kind_and_reason() {
        let counts = Counts::new();
        counts.view(Kind::Srv, Why::Native);
        counts.view(Kind::Srv, Why::Native);
        counts.view(Kind::Srv, Why::NoHostTexture);
        counts.view(Kind::Cbv, Why::Constant);
        let (views, _) = counts.take();
        assert_eq!(views[Kind::Srv as usize][Why::Native as usize], 2);
        assert_eq!(views[Kind::Srv as usize][Why::NoHostTexture as usize], 1);
        assert_eq!(views[Kind::Cbv as usize][Why::Constant as usize], 1);
        assert_eq!(counts.take().0.iter().flatten().sum::<u64>(), 0);
    }

    #[test]
    fn what_cannot_be_made_is_named_without_a_device() {
        // 12-20 (nulls). A null resource is a null view: a native null slot of
        // its kind (it keeps the shape the title described), no longer "no resource".
        assert!(matches!(resolve(&View::Shader(0, None)), Ok(What::Null { unordered: false, desc: None })));
        let words = [28, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(matches!(resolve(&View::Shader(0, Some(words))), Ok(What::Null { unordered: false, desc: Some(d) }) if d == words));
        assert!(matches!(resolve(&View::Unordered(0, 0, None)), Ok(What::Null { unordered: true, desc: None })));
        assert!(matches!(resolve(&View::Unordered(0, 0, Some(words))), Ok(What::Null { unordered: true, desc: Some(d) }) if d == words));
        // A placed unordered view of a texture is still left: no host texture is made for it.
        assert_eq!(resolve(&View::Placed(true, [0; 14], [0; 16])).err(), Some(Why::Placed));
        assert_eq!(kind_of(&View::Placed(true, [0; 14], [0; 16])), Kind::Uav);
    }

    // 12-20 (nulls). A null slot is a slot like any: it sits in its row (shader or
    // unordered), holds no record of a buffer's, and when it replaces a hole the
    // hole is gone (the table check then takes it as current, never as a hole).
    #[test]
    fn a_null_view_is_a_native_slot_in_its_kinds_row_and_replaces_a_hole() {
        let srv = What::Null { unordered: false, desc: None };
        let uav = What::Null { unordered: true, desc: None };
        assert_eq!((row_of(&srv), row_of(&uav)), (Kind::Srv as usize, Kind::Uav as usize));
        assert_eq!((meta_word(&srv), meta_word(&uav)), (0, 0));
        let heap = NativeHeap::build(0x7700_0000, 0, 16, true, true);
        // The title wrote a view with no resource earlier and it was left (the old way).
        heap.drop_slot(3, Some(hole_code(Kind::Srv as usize, Why::NoResource)));
        assert_eq!((heap.slots.holes(), heap.slots.has(3)), (1, false));
        let made = Slot { key: 77, what: srv, keep: None, cbv_word: 0 };
        finish(&heap, 3, Kind::Srv, Ok(made));
        assert_eq!((heap.slots.holes(), heap.slots.has(3), heap.slots.hole(3)), (0, true, None));
        assert_eq!(heap.slots.get(3).map(|s| s.key), Some(77));
        // The unordered one in the ring/pool's slot index is as native as a title slot.
        let pooled = NativeHeap::build_with(0x7710_0000, 0, 16, true, true, 8);
        finish(&pooled, 20, Kind::Uav, Ok(Slot { key: 5, what: uav, keep: None, cbv_word: 0 }));
        assert!(pooled.pooled.has(20) && !pooled.slots.has(20) && pooled.pooled.holes() == 0);
        // Dropped later (the title wrote another view), it is not native any more.
        pooled.drop_slot(20, None);
        assert!(!pooled.pooled.has(20));
    }

    // 12-20 (nulls). A null slot is made (on a host that has a device) or refused
    // for the host's absence only: never for a reason of the view itself (misfit,
    // outside, no texture).
    #[test]
    fn a_null_view_is_only_refused_for_want_of_a_device() {
        let heap = NativeHeap::build(0x7720_0000, 0, 16, true, true);
        for unordered in [false, true] {
            let err = heap.make(2, &What::Null { unordered, desc: None }).err();
            assert!(matches!(err, None | Some(Why::NoHeap)), "{unordered}: {err:?}");
        }
        // A sampler heap takes no view: the kind of heap is judged as for any view.
        let samplers = NativeHeap::build(0x7730_0000, 1, 16, true, true);
        assert_eq!(samplers.make(2, &What::Null { unordered: false, desc: None }).err(), Some(Why::NoHeap));
    }

    // 12-20 (nulls). The registry's placed views are made where the descriptor is
    // (the host texture is made, or found, by `host::make`); they are no longer
    // left as "placed".
    #[test]
    fn a_placed_view_of_the_texture_registry_is_made_not_left() {
        let mut desc = [0u32; 16];
        desc[0] = 28;
        desc[1] = 4;
        // An address no texture object lies at: the registry's.
        desc[10] = 0x1234_0000;
        let view = View::Placed(false, [0; 14], desc);
        assert!(crate::texevents::takes(&view));
        assert!(matches!(resolve(&view), Ok(What::Shader(View::Placed(false, ..)))));
    }

    #[test]
    fn samplers_and_constants_are_made_where_the_descriptor_is() {
        // Judged without a device: the heap and the extents say the rest.
        assert!(matches!(resolve(&View::Sampler([0; 13])), Ok(What::Sampler(_))));
        assert!(matches!(resolve(&View::ConsoleSampler([0; 27])), Ok(What::Sampler(_))));
        assert!(matches!(resolve(&View::Constant(0x1000, 256)), Ok(What::Buffer(_))));
        // A placed view of a buffer (resource kind 1) is a buffer view.
        let mut resource = [0; 14];
        resource[0] = 1;
        assert!(matches!(resolve(&View::Placed(false, resource, [0; 16])), Ok(What::Buffer(_))));
        assert!(matches!(resolve(&View::Placed(true, resource, [0; 16])), Ok(What::Buffer(_))));
    }

    #[test]
    fn buffer_views_with_no_extent_are_outside_native_memory() {
        // No extent exists in the tests: a placed buffer view reads nothing
        // of the title's and the host is not asked.
        let mut resource = [0; 14];
        resource[0] = 1;
        let (base, words, counter) = buffer_of(&View::Placed(false, resource, [0; 16])).expect("placed buffer view");
        assert_eq!((base, words, counter), (0, [0; 10], None));
        // A view of a buffer with no description names no memory.
        assert!(buffer_of(&View::Shader(0, None)).is_none());
        assert_eq!(in_extent(0x1000, 0, 4, 4).err(), Some(Why::Outside));
        assert_eq!(in_extent(0x1000, 0, 4, 0).err(), Some(Why::Refused));
        assert_eq!(in_extent(u64::MAX, 1, 4, 4).err(), Some(Why::Refused));
    }

    #[test]
    fn every_reason_has_words_and_the_old_ones_keep_their_place() {
        assert_eq!(WHY_NAMES.len(), WHYS);
        assert_eq!(Why::Constant as usize, 8);
        assert_eq!(Why::Outside as usize, 9);
        assert_eq!(Why::Misfit as usize, WHYS - 1);
        let counts = Counts::new();
        counts.view(Kind::Sampler, Why::Native);
        counts.view(Kind::Cbv, Why::Outside);
        counts.copies[FILL_MADE].fetch_add(3, Relaxed);
        let (views, copies) = counts.take();
        assert_eq!(views[Kind::Sampler as usize][Why::Native as usize], 1);
        assert_eq!(views[Kind::Cbv as usize][Why::Outside as usize], 1);
        assert_eq!(copies[FILL_MADE], 3);
        assert_eq!(copies.len(), COPIES);
    }

    // 12-20 (pooltables). The pool's slots come out of the title's share of the
    // 1,000,000, with or without the alternate region.
    #[test]
    fn the_pool_slots_come_out_of_the_titles_share_of_the_ceiling() {
        let (held, alt) = shape_pool(0, true, 1_245_184, true, 262_144);
        // (12-20, ringtwins) With the alternate region, the ring's twins take as many again.
        assert_eq!((alt, held + 3 + alt + 2 * 262_144), (ALT_MAX, VIEW_CAP));
        assert_eq!(held, 868_925 - 2 * 262_144);
        let (held, alt) = shape_pool(0, true, 1_245_184, false, 262_144);
        assert_eq!((alt, held + 262_144), (0, VIEW_CAP));
        // A small heap keeps all its slots, and none for the pool is the old shape.
        assert_eq!(shape_pool(0, true, 1000, true, 5000), (1000, 1000));
        assert_eq!(shape_pool(0, true, 1_245_184, true, 0), shape(0, true, 1_245_184, true));
    }

    #[test]
    fn the_first_big_view_heap_takes_the_pool_and_only_with_the_switch() {
        assert_eq!(pool_for(true, 0, true, 1_245_184, false, 4096), 4096);
        assert_eq!(pool_for(false, 0, true, 1_245_184, false, 4096), 0);
        // Taken already, a small heap, a heap the draws do not bind, a sampler heap.
        assert_eq!(pool_for(true, 0, true, 1_245_184, true, 4096), 0);
        assert_eq!(pool_for(true, 0, true, 4096, false, 4096), 0);
        assert_eq!(pool_for(true, 0, false, 1_245_184, false, 4096), 0);
        assert_eq!(pool_for(true, 1, true, 1_245_184, false, 4096), 0);
        // With the switch off (this process), a registered heap has no pool slots.
        register(0x7500_0000, 0, 1_245_184, true);
        let (heap, _) = find(0x7500_0000).unwrap();
        assert_eq!((heap.ring.size(), heap.span(), heap.limit()), (0, heap.count, heap.count));
        forget(0x7500_0000);
    }

    // 12-20 (pooltables). Layout: title slots, pool slots, the null slot, the
    // alternates, a null slot, the shifts; the clamp covers the pool.
    #[test]
    fn the_pool_sits_between_the_title_slots_and_the_null_slot() {
        let heap = NativeHeap::build_with(0x7510_0000, 0, 1000, true, true, 200);
        let (limit, alt) = (heap.heap_word(0).unwrap(), heap.heap_word(1).unwrap());
        // (12-20, ringtwins) The room is the main places and one for each ring slot.
        assert_eq!((limit, alt, heap.span(), heap.total()), (1200, 1200, 1200, 1200 + 3 + 1000 + 200));
        assert_eq!((heap.shift_slot(), heap.total() - 1), (limit + alt + 2, limit + alt + 2));
        // Indices of the pool's slots are no more than the clamp, so they are read, not nulled.
        assert!((1000..1200).all(|i| i.min(limit) == i));
        // Not roomy: the pool just follows the title's slots.
        let plain = NativeHeap::build_with(0x7520_0000, 0, 1000, true, false, 200);
        assert_eq!((plain.total(), plain.heap_word(0)), (1200, None));
    }

    #[test]
    fn a_pool_address_is_a_slot_after_the_titles_and_back() {
        let heap = NativeHeap::build_with(0x7530_0000, 0, 100, true, true, 50);
        let pool = 0x1_0000_0000u64;
        // The pool is 40 slots long: its slots 0..40 are native, the rest is not.
        let window = heap.window_in(pool, pool + 40 * 32);
        assert_eq!(window, Some((pool, 40)));
        assert_eq!(heap.index_in(pool, window), Some(100));
        assert_eq!(heap.index_in(pool + 32 * 39, window), Some(139));
        assert_eq!(heap.index_in(pool + 32 * 40, window), None);
        assert_eq!(heap.index_in(pool - 32, window), None);
        // The title's slots are found as before, with or without a window.
        assert_eq!(heap.index_in(0x7530_0000 + 32 * 99, window), Some(99));
        assert_eq!(heap.index_in(0x7530_0000 + 32 * 100, window), None);
        assert_eq!(heap.index_in(pool, None), None);
        // The handle of a slot is the address it came from.
        for i in [0u32, 99, 100, 139] {
            assert_eq!(heap.index_in(heap.handle_in(i, window), window), Some(i));
        }
        assert_eq!(heap.handle_in(120, window), pool + 20 * 32);
        // (12-20, ring) The pool is no longer cut to the ring's size: its slots are
        // staged, up to the staging heap's most. None known, or not on 32 bytes, is no window.
        assert_eq!(heap.window_in(pool, pool + 4096 * 32), Some((pool, 4096)));
        assert_eq!(heap.window_in(pool, pool + (u64::from(STAGING_MAX) + 10) * 32), Some((pool, STAGING_MAX)));
        assert_eq!(heap.window_in(0, 0), None);
        assert_eq!(heap.window_in(pool + 8, pool + 4096), None);
        assert_eq!(heap.window_in(pool + 64, pool), None);
        // A heap with no pool slots has no window.
        assert_eq!(NativeHeap::build(0x7540_0000, 0, 100, true, true).window_in(pool, pool + 4096), None);
    }

    #[test]
    fn the_pool_slots_are_kept_apart_from_the_titles() {
        let heap = NativeHeap::build_with(0x7550_0000, 0, 100, true, true, 50);
        heap.slots_of(7).put(7, slot_r(1));
        heap.slots_of(120).put(120, slot_r(2));
        assert!(heap.slots.get(7).is_some() && heap.pooled.get(7).is_none());
        assert!(heap.pooled.get(120).is_some() && heap.slots.get(120).is_none());
        // A later fill replaces a pool slot; it was there ("replaced").
        assert!(heap.pooled.has(120) && !heap.pooled.has(121) && !heap.pooled.has(7));
        heap.slots_of(120).put(120, slot_r(3));
        assert_eq!(heap.pooled.get(120).map(|s| s.key), Some(3));
        // Holes of the pool do not count against the title's heap.
        heap.slots_of(130).leave(130, 4);
        assert_eq!((heap.slots.holes(), heap.pooled.holes()), (0, 1));
    }

    fn slot_r(key: u64) -> Slot<ID3D12Resource> {
        Slot { key, what: What::Shader(View::Shader(0, None)), keep: None, cbv_word: 0 }
    }

    #[test]
    fn a_buffer_view_in_the_pool_is_left_for_the_old_path_and_a_constant_is_not() {
        // With no alternate region (the switch off) the pool's slots take no buffer view.
        let heap = NativeHeap::build_with(0x7560_0000, 0, 100, true, false, 50);
        let buffer = What::Buffer(View::Shader(0, None));
        assert_eq!(heap.make(120, &buffer).err(), Some(Why::Misfit));
        let (_, _, fits, _) = COUNTS.take_more();
        assert!(fits[Fit::PoolTwin as usize] >= 1);
        assert_eq!(FIT_NAMES.len(), FITS);
        // 12-20 (twins). With the region the pool's slots get a place in it like any slot:
        // not refused for want of a twin (with no device here, the host's absence).
        let roomy = NativeHeap::build_with(0x7561_0000, 0, 100, true, true, 50);
        assert_eq!(roomy.twins.use_of().2, 100);
        // (12-20, twins) Refused for the test's missing device or native memory, never for a twin.
        assert!(matches!(roomy.make(120, &buffer).err(), Some(Why::NoHeap | Why::Buffer)));
        let heap = roomy;
        // The title's own slots are judged where the descriptor is made, as before:
        // with no device here that is the host's absence, not the pool's reason.
        assert_ne!(heap.make(5, &buffer).err(), Some(Why::Misfit));
    }

    // 12-20 (ring). The ring is far smaller than the fixed region was, so the
    // title's main heap keeps more of the 1,000,000 than with that region.
    #[test]
    fn the_ring_leaves_the_main_heap_more_than_the_fixed_pool_region_did() {
        let ring = 131_072;
        let (held, alt) = shape_pool(0, true, 1_245_184, true, ring);
        assert_eq!(held + 3 + alt + 2 * ring, VIEW_CAP);
        let (before, _) = shape_pool(0, true, 1_245_184, true, 262_144);
        assert!(held > before, "{held} against {before}");
        // The pool's own slots take nothing of the visible heap's ceiling: only the ring does.
        let heap = NativeHeap::build_with(0x7570_0000, 0, 1_245_184, true, true, ring);
        assert_eq!((heap.span(), heap.total(), heap.limit()), (held + ring, VIEW_CAP, held));
        let pool = 0x1_0000_0000u64;
        let slots = 884_736u32;
        assert_eq!(heap.window_in(pool, pool + u64::from(slots) * 32), Some((pool, slots)));
        assert!(slots > ring, "the pool is bigger than the ring and still has every slot");
    }

    // 12-20 (ringtwins). A ring slot's dword is a title slot's: the staged shift,
    // and the field of the ring slot's own twin place; no twin, no field.
    #[test]
    fn a_ring_copy_writes_each_slots_twin_place_and_keeps_its_shift() {
        let heap = NativeHeap::build_with(0x7600_0000, 0, 1000, true, true, 64);
        let (alt, room) = (heap.alt, heap.room());
        assert_eq!((alt, room), (1000, 1064));
        // The twin copied to ring slot `r` is at host slot `span + alt + 1 + r`:
        // after the main region, before the null slot that ends the region.
        let staged = [STAGED_TWIN | 8, 0, STAGED_NONE, STAGED_TWIN];
        let at = 10;
        let words: Vec<u32> = staged.iter().enumerate().map(|(k, &w)| ring_word(w, heap.ring_field(at + k as u32))).collect();
        assert_eq!(words[0], 8 | (heap.ring_field(10) << 4));
        assert_eq!((words[1], words[2]), (0, 0), "no twin: the shader reads the null slot");
        assert_eq!(words[3], heap.ring_field(13) << 4);
        for (&word, k) in words.iter().zip(0u32..).filter(|(w, _)| **w != 0) {
            let twin = heap.span() + (word >> 4);
            assert_eq!(twin, heap.span() + alt + 1 + at + k);
            assert!(twin > heap.span() + alt && twin < heap.shift_slot() - 1);
        }
        // The last ring slot's twin is the last place of the region.
        assert_eq!(heap.span() + heap.ring_field(63), heap.shift_slot() - 2);
        // Places of a title slot are never one of a ring slot's.
        assert!(heap.ring_field(0) > alt);
    }

    #[test]
    fn a_staged_table_reports_its_first_slot_with_no_twin() {
        let words: Vec<AtomicU32> = [STAGED_TWIN, 0, STAGED_NONE, STAGED_TWIN | 4, STAGED_NONE].into_iter().map(AtomicU32::new).collect();
        assert_eq!(staged_first_lacking(&words, 0, 5), Some(2));
        assert_eq!(staged_first_lacking(&words, 3, 2), Some(1));
        assert_eq!(staged_first_lacking(&words, 0, 2), None);
        // A table past the end, or of no slots, lacks nothing.
        assert_eq!((staged_first_lacking(&words, 4, 100), staged_first_lacking(&words, 9, 3), staged_first_lacking(&words, 2, 0)), (Some(0), None, None));
        // The count follows the words as they change, and never goes under 0.
        let lacking = AtomicU32::new(0);
        count_lacking(&lacking, 0, STAGED_NONE);
        count_lacking(&lacking, STAGED_NONE, STAGED_NONE);
        count_lacking(&lacking, 0, STAGED_TWIN | 12);
        assert_eq!(lacking.load(Relaxed), 1);
        count_lacking(&lacking, STAGED_NONE, 0);
        count_lacking(&lacking, STAGED_NONE, STAGED_TWIN);
        assert_eq!(lacking.load(Relaxed), 0);
    }

    // 12-20 (ringtwins). The pool's buffer views no longer fill the main region:
    // a heap's places are the title slots' only (a pool slot is no slot of it).
    #[test]
    fn pool_slots_take_no_place_of_the_main_region() {
        let heap = NativeHeap::build_with(0x7610_0000, 0, 100, true, true, 50);
        assert_eq!(heap.twins.use_of(), (0, 0, 100));
        // A slot past the title's is none of the region's: no place, no mark.
        assert_eq!((heap.twins.give(120), heap.twins.lacking()), (None, 0));
        assert!(!heap.can_twin(120), "no staging heap here, so no twin for a pool slot");
        assert!(heap.can_twin(5));
        // With no staged slot nothing is lacking; the title's place count is unmoved.
        assert_eq!(heap.ring_twin_report(), (0, (0, 0, 50)));
        assert_eq!(heap.twinless(100, Some(4)), None);
        assert_eq!(heap.twins.use_of(), (0, 0, 100));
    }

    #[test]
    fn the_falls_back_are_split_by_heap_and_view_kind() {
        let code = hole_code(Kind::Uav as usize, Why::Outside);
        note_hole(true, Some(code));
        note_hole(true, Some(code));
        note_hole(false, None);
        note_twin(true, Kind::Srv as usize);
        note_twin(false, NO_RECORD);
        let text = fallback_split().expect("counted");
        for part in [
            "Hole in ring tables: unordered (buffer outside native memory) 2",
            "Hole in main-heap tables: no view record (view never seen by the layer) 1",
            "twin missing in ring tables: shader 1",
            "twin missing in main-heap tables: no view record 1",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        // Taken: nothing is said twice.
        assert_eq!(fallback_split(), None);
    }

    #[test]
    fn a_table_copy_is_current_until_one_of_its_slots_is_written() {
        let stamps: Vec<AtomicU64> = [3, 9, 4, 2].into_iter().map(AtomicU64::new).collect();
        assert!(unchanged_since(&stamps, 0, 4, 9));
        assert!(!unchanged_since(&stamps, 0, 4, 8));
        // Only the table's own slots count.
        assert!(unchanged_since(&stamps, 2, 2, 4));
        assert!(!unchanged_since(&stamps, 1, 2, 4));
        // A slot written again has a later stamp than the copy.
        stamps[2].store(10, Relaxed);
        assert!(!unchanged_since(&stamps, 2, 2, 9));
        // Past the end is no slot; an empty table never changes.
        assert!(unchanged_since(&stamps, 3, 100, 2));
        assert!(unchanged_since(&stamps, 9, 4, 0));
        assert!(unchanged_since(&stamps, 1, 0, 0));
    }

    #[test]
    fn without_a_staging_heap_a_pool_table_has_no_copy_and_nothing_breaks() {
        let heap = NativeHeap::build_with(0x7580_0000, 0, 100, true, true, 50);
        // No pool is known and no device here: no staging heap, no extent, no ring copy.
        assert!(heap.staging().is_none());
        assert_eq!(heap.extent(120), 0);
        assert_eq!(heap.extent(5), 0);
        heap.touch(120);
        heap.note_extent(120, 4);
        assert_eq!(heap.extent(120), 0);
        // The ring itself stands, empty.
        let report = heap.ring_report();
        assert_eq!((report.size, report.used, report.tables, report.full), (50, 0, 0, 0));
        // A heap that takes no pool has a ring of none.
        assert_eq!(NativeHeap::build(0x7590_0000, 0, 100, true, true).ring.size(), 0);
    }

    #[test]
    fn pool_tables_are_counted_by_themselves() {
        let counts = Counts::new();
        counts.spot(Spot::PoolFilled, 2);
        counts.spot(Spot::PoolMade, 9);
        counts.spot(Spot::PoolLeft, 1);
        counts.spot(Spot::PoolReplaced, 4);
        let (_, _, _, spots) = counts.take_more();
        assert_eq!(
            [spots[Spot::PoolFilled as usize], spots[Spot::PoolMade as usize], spots[Spot::PoolLeft as usize], spots[Spot::PoolReplaced as usize]],
            [2, 9, 1, 4]
        );
        assert_eq!(spots.len(), SPOTS);
    }

    #[test]
    fn a_table_fill_outside_every_heap_is_counted_not_made() {
        register(0x7200_0000, 0, 4, true);
        // A layout of no entries at an address in no heap.
        filled(0x7300_0000, 0);
        let (_, copies) = COUNTS.take();
        assert!(copies[FILL_NO_HEAP] >= 1);
        forget(0x7200_0000);
    }

    // 12-20 (rawbuf). A heap with raw primaries has no twin region: the null
    // slot, one more, and the view of the per-slot tables follow its slots and ring.
    #[test]
    // 12-20 (typedraw). A raw heap keeps a region for the raw twins of typed buffer
    // views (up to RAW_ALT places); its ring still takes none.
    fn a_raw_heap_has_a_typed_twin_region_and_the_ring_takes_no_twin_places() {
        let heap = NativeHeap::build_raw(0x7800_0000, 0, 1000, true, true, 64, true);
        assert!(heap.raw);
        assert_eq!((heap.alt, heap.room()), (1000, 1000));
        assert_eq!(heap.span(), 1000 + 64);
        assert_eq!(heap.total(), heap.span() + 3 + 1000);
        // The tables' view sits after the null slot, the region and one more; the shader
        // finds it at `limit + room + 2` from words 0 and 1.
        assert_eq!(heap.shift_slot(), heap.span() + 2 + 1000);
        assert_eq!((heap.heap_word(0), heap.heap_word(1)), (Some(heap.span()), Some(1000)));
        assert_eq!(heap.twins.use_of(), (0, 0, 1000));
        // No typed view lacks a twin yet: a draw is not refused for it.
        assert_eq!((heap.twinless(0, Some(1000)), heap.twinless(0, None), heap.twinless_whole()), (None, None, None));
        // The same heap with twins for every buffer view also gives its ring places.
        let twinned = NativeHeap::build_raw(0x7810_0000, 0, 1000, true, true, 64, false);
        assert_eq!((twinned.alt, twinned.room()), (1000, 1064));
        assert_eq!(twinned.total(), heap.total() + 64);
        // A heap with no per-slot tables is not raw, whatever was asked of it.
        assert!(!NativeHeap::build_raw(0x7820_0000, 0, 100, true, false, 0, true).raw);
        assert!(!NativeHeap::build_raw(0x7830_0000, 1, 100, true, true, 0, true).raw);
        // A view heap the draws never bind makes raw primaries too (its copies carry them).
        assert!(NativeHeap::build_raw(0x7840_0000, 0, 100, false, true, 0, true).raw);
    }

    #[test]
    fn a_raw_heap_gives_the_title_all_but_three_slots_and_the_ring_of_the_ceiling() {
        let (held, alt) = shape_raw(0, true, 1_245_184, true, 131_072, true);
        // 12-20 (typedraw). The typed views' twin region takes RAW_ALT places.
        assert_eq!((held, alt), (VIEW_CAP - 3 - RAW_ALT - 131_072, RAW_ALT));
        // The twin region for every buffer view took 131,072 places and the ring as many again.
        let (before, region) = shape_raw(0, true, 1_245_184, true, 131_072, false);
        assert_eq!(region, ALT_MAX);
        assert_eq!(held - before, ALT_MAX + 131_072 - RAW_ALT);
        // Small heaps keep every slot; a heap that is not the roomy kind changes nothing.
        assert_eq!(shape_raw(0, true, 1000, true, 0, true), (1000, 1000));
        assert_eq!(shape_raw(0, false, 5000, true, 0, true), shape_raw(0, false, 5000, true, 0, false));
        assert_eq!(shape_raw(1, true, 20, true, 0, true), (20, 0));
    }

    // 12-20 (rawbuf). A ring copy's dword is the staged slot's word, remainder and
    // raw constant tag both: no twin place. A staged word holds it above the low four bits.
    #[test]
    fn a_raw_ring_word_keeps_the_remainder_and_the_constant_tag_and_has_no_place() {
        for shift in [0, 4, 8, 12] {
            for tag in [0, NATIVE_RAW_CBV] {
                let word = shift | tag;
                assert_eq!(ring_word_raw(word << 4), word);
                // The staged bits of a twin never come out of it.
                assert_eq!(ring_word_raw(word << 4) >> 4, 0, "no twin place");
                // The twin code's own reading of such a word (no twin bit set) agrees.
                assert_eq!(ring_word_raw(word << 4), ring_word(word << 4, 37));
            }
        }
        assert_eq!(ring_word_raw(0), 0);
    }

    // 12-20 (rawbuf). One word for both switches: a raw buffer view's remainder and
    // a raw constant's tag and shift are written as they are, no twin place above.
    #[test]
    fn a_raw_slots_word_is_its_remainder_or_its_constant_word_and_nothing_else() {
        let mut words = vec![0u32; 32];
        let shifts = Shifts::new(None, words.as_mut_ptr(), 16, false);
        shifts.set(3, 12);
        shifts.set(4, 0);
        shifts.set(5, NATIVE_RAW_CBV | 8);
        shifts.set(40, 8);
        assert_eq!(words[3] & 15, 12);
        assert_eq!(words[3] >> 4, 0, "no twin place");
        assert_eq!(words[4], 0);
        assert_eq!((words[5] & NATIVE_RAW_CBV, words[5] & 12, words[5] >> 4), (NATIVE_RAW_CBV, 8, 0));
        assert!(words[16..].iter().all(|&w| w == 0), "a slot past the table is no write");
        // A remainder never has the constant tag, so the shader's tag test is for constants alone.
        for remainder in [0, 4, 8, 12] {
            assert_eq!(remainder & NATIVE_RAW_CBV, 0);
        }
    }

    fn placed(uav: bool, words: [u32; 10]) -> View {
        let mut resource = [0u32; 14];
        resource[0] = 1;
        let mut desc = [0u32; 16];
        desc[..10].copy_from_slice(&words);
        View::Placed(uav, resource, desc)
    }

    fn srv_words(dimension: D3D12_SRV_DIMENSION, stride: u32, flags: D3D12_BUFFER_SRV_FLAGS) -> [u32; 10] {
        view_words(&D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: dimension,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { FirstElement: 4, NumElements: 8, StructureByteStride: stride, Flags: flags },
            },
        })
    }

    fn uav_words(dimension: D3D12_UAV_DIMENSION, stride: u32, flags: D3D12_BUFFER_UAV_FLAGS) -> [u32; 10] {
        view_words(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: dimension,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: 4, NumElements: 8, StructureByteStride: stride, CounterOffsetInBytes: 0, Flags: flags },
            },
        })
    }

    // 12-20 (rawbuf). Structured and raw views are made raw, by kind; typed, constant
    // and non-buffer views keep their own descriptors.
    #[test]
    fn structured_and_raw_views_are_raw_kinds_and_typed_ones_are_not() {
        let (srv, uav) = (D3D12_SRV_DIMENSION_BUFFER, D3D12_UAV_DIMENSION_BUFFER);
        assert_eq!(raw_kind(&placed(false, srv_words(srv, 16, D3D12_BUFFER_SRV_FLAG_NONE))), Some(0));
        assert_eq!(raw_kind(&placed(true, uav_words(uav, 16, D3D12_BUFFER_UAV_FLAG_NONE))), Some(1));
        assert_eq!(raw_kind(&placed(false, srv_words(srv, 0, D3D12_BUFFER_SRV_FLAG_RAW))), Some(2));
        assert_eq!(raw_kind(&placed(true, uav_words(uav, 0, D3D12_BUFFER_UAV_FLAG_RAW))), Some(3));
        // Typed: no stride, no raw flag.
        assert_eq!(raw_kind(&placed(false, srv_words(srv, 0, D3D12_BUFFER_SRV_FLAG_NONE))), None);
        assert_eq!(raw_kind(&placed(true, uav_words(uav, 0, D3D12_BUFFER_UAV_FLAG_NONE))), None);
        // A constant view (raw or not, it has its own word) and a view that is not of a buffer.
        assert_eq!(raw_kind(&View::Constant(0x1000, 256)), None);
        assert_eq!(raw_kind(&placed(false, srv_words(D3D12_SRV_DIMENSION_TEXTURE2D, 16, D3D12_BUFFER_SRV_FLAG_NONE))), None);
        assert_eq!(raw_kind(&placed(true, uav_words(D3D12_UAV_DIMENSION_TEXTURE2D, 16, D3D12_BUFFER_UAV_FLAG_NONE))), None);
        // With no extent to find the bytes in, no remainder is known: 0, as for a view that is not raw.
        let structured = placed(false, srv_words(srv, 16, D3D12_BUFFER_SRV_FLAG_NONE));
        assert_eq!(raw_remainder(&What::Buffer(structured)), 0);
        assert_eq!(raw_remainder(&What::Buffer(View::Constant(0x1000, 256))), 0);
        assert_eq!(raw_remainder(&What::Null { unordered: false, desc: None }), 0);
    }

    #[test]
    fn one_buffer_decode_supplies_the_original_span_and_primary_kind() {
        for (uav, words, bytes) in [
            (false, srv_words(D3D12_SRV_DIMENSION_BUFFER, 16, D3D12_BUFFER_SRV_FLAG_NONE), 16),
            (true, uav_words(D3D12_UAV_DIMENSION_BUFFER, 20, D3D12_BUFFER_UAV_FLAG_NONE), 20),
            (false, srv_words(D3D12_SRV_DIMENSION_BUFFER, 0, D3D12_BUFFER_SRV_FLAG_RAW), 4),
            (true, uav_words(D3D12_UAV_DIMENSION_BUFFER, 0, D3D12_BUFFER_UAV_FLAG_RAW), 4),
        ] {
            let view = placed(uav, words);
            assert_eq!(buffer_details(&view).unwrap(), (uav, 0, 4, 8, bytes, raw_kind(&view)));
            let meta = batch::primary_meta(raw_kind(&view).unwrap(), bytes);
            assert_eq!(meta, slot_meta(&What::Buffer(view), 0));
        }
    }

    #[test]
    fn constant_source_distinguishes_padding_raw_policy_and_remaps() {
        let view = View::Constant(0x1004, 16);
        let probe = |id, raw, fits| constant_probe(0, &view, id, raw, fits).unwrap().key;
        let a = probe(1, true, true);
        assert_eq!(a, probe(1, true, true));
        assert_ne!(a, probe(1, true, false));
        assert_ne!(a, probe(1, false, true));
        assert_ne!(a, probe(2, true, true));
    }

    // 12-20 (rawbuf). The remainder is what the raw view begins below the view's first
    // byte, on the 16 bytes at or below; whole dwords cover the view's end.
    #[test]
    fn a_raw_primary_begins_on_sixteen_bytes_and_records_the_remainder() {
        // A view from byte 28 of 64 bytes: begins at byte 16 (dword 4), 12 bytes early.
        assert_eq!(raw_from(28, 64, 1024, true).unwrap(), Some((4, 19, 12)));
        // On a 16-byte start nothing is early.
        assert_eq!(raw_from(32, 16, 1024, true).unwrap(), Some((8, 4, 0)));
        // A start inside a dword has no raw view; a view past its buffer is cut at its end.
        assert!(raw_from(30, 8, 1024, true).is_err());
        assert_eq!(raw_from(1000, 100, 1024, true).unwrap(), Some((248, 8, 8)));
        // Nothing of the view in its buffer: the null view, with no remainder.
        assert_eq!(raw_from(1024, 16, 1024, true).unwrap(), None);
        assert_eq!(raw_from(8, 0, 1024, true).unwrap(), None);
    }

    #[test]
    fn raw_made_views_are_counted_by_kind_per_frame() {
        assert_eq!(raw_made_line(&[0, 0, 0, 0], 10.0), None);
        let text = raw_made_line(&[100, 20, 0, 5], 10.0).unwrap();
        assert!(text.contains("structured shader 10.0"), "{text}");
        assert!(text.contains("structured unordered 2.0"), "{text}");
        assert!(text.contains("raw shader 0.0") && text.contains("raw unordered 0.5"), "{text}");
        assert_eq!(RAW_KIND_NAMES.len(), RAW_KINDS);
    }

    // 12-20 (viewcache). Without the switch no cache is made or asked: a slot is
    // made as it was, and a table fill reads the title's view list.
    #[test]
    fn with_the_view_cache_off_the_old_path_stays() {
        let on = enabled() && std::env::var("LARP_NATIVE_VIEWCACHE").is_ok_and(|v| v.trim() == "1");
        assert_eq!(viewcache_enabled(), on);
        // Render target and depth heaps have no cache whatever the switch says.
        assert!(lane(2).is_none() && lane(3).is_none());
        if !on {
            assert!(lane(0).is_none() && lane(1).is_none());
            assert!(decoded().is_none());
            assert!(viewcache_text(1.0).is_none());
            // A decode is the title's own: no record at handle 0 names a view.
            assert_eq!(decode(0), None);
            // The end of an entry has no cache to tell.
            view_ended(1, 1);
            assert!(DECODED.get().is_none());
        }
    }

    // 12-20 (viewcache). The timers still add up with the cache's own kind.
    #[test]
    fn the_cache_has_a_timer_of_its_own() {
        assert_eq!(TIMER_NAMES.len(), TIMERS);
        assert_eq!(TIMER_NAMES[T_CACHE], "view cache keys");
        assert_eq!(TIMER_NAMES[T_COPY], "copies");
        assert!([T_FILL, T_VIEW, T_COPY, T_RING, T_RECORD, T_CACHE].iter().enumerate().all(|(n, &t)| n == t));
    }

    // 12-20 (viewcache). What a cached entry holds is plain words, copied out of
    // the entry as they are (no part of a slot's record is rebuilt on a hit).
    #[test]
    fn an_entry_carries_the_words_a_slot_keeps() {
        let cbv = What::Buffer(View::Constant(0x4000, 64));
        let words = Words { cbv: NATIVE_RAW_CBV | 8, rem: 0, meta: slot_meta(&cbv, NATIVE_RAW_CBV | 8) };
        assert_eq!(words.meta, 16, "a raw constant is read as 16-byte rows");
        let copy = words;
        assert_eq!(copy, words);
    }
}
