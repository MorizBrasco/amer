// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The engine's functions around structures for rays ([`super::super::rays`]): their memory, their sizes, those of the game's files, and what
//! builds, copies and unpacks them.
use std::sync::atomic::AtomicBool;
use super::super::rays::Inputs;
use super::*;

/// What is known of the engine here.
pub(super) mod place {
    /// Which half of the memory for records of structures that are built every frame is filled, and how far each is.
    pub(crate) const TRANSIENT_HALF: usize = 0x75A_4824;
    pub(crate) const TRANSIENT: usize = 0x75A_4810;
    /// Structures to be given back, by list: how many, and (behind four bytes) where they are, of [`GONE`] bytes each.
    pub(crate) const LISTS_GONE: usize = 0x840_A4D4;
    pub(crate) const GONE: usize = 0x30;
    /// The engine's import of the builder's question how big a structure gets.
    pub(crate) const SIZES: usize = 0x679_3F98;
    /// Where the engine copies the bytes of a file's structure into memory of its own, to bring them up to date from then on.
    pub(crate) const BYTES_COPIED: usize = 0x4EE_17BD;
    pub(crate) const BYTES_COPIED_CALL: [u8; 5] = [0xE8, 0x9E, 0xED, 0x05, 0x01];
    /// Of this frame: how many materials (16 bits), max new file structures, and counted/max/going RTAS bytes.
    pub(crate) const MATERIALS_USED: usize = 0x840_D918;
    pub(crate) const FILES_NEW_MOST: usize = 0x840_D908;
    pub(crate) const BYTES_COUNTED: usize = 0x840_DB10;
    pub(crate) const BYTES_MOST: usize = 0x842_07F0;
    pub(crate) const BYTES_GOING: usize = 0x842_0800;
    /// Five 7-byte subtractions that shrink the RTAS budget by pending-free bytes (`keep_room`, `LARP_PC_RAYS_STEADY=0` disables).
    pub(crate) const GOING_TAKEN_OFF: [(usize, [u8; 7]); 5] = [
        (0x29_1FE7, [0x4C, 0x2B, 0x15, 0x12, 0xE8, 0x18, 0x08]),
        (0x29_385E, [0x48, 0x2B, 0x0D, 0x9B, 0xCF, 0x18, 0x08]),
        (0x4EE_1547, [0x48, 0x2B, 0x15, 0xB2, 0xF2, 0x53, 0x03]),
        (0x503_C7D9, [0x48, 0x2B, 0x15, 0x20, 0x40, 0x3E, 0x03]),
        (0x4EE_28F6, [0x48, 0x2B, 0x15, 0x03, 0xDF, 0x53, 0x03]),
    ];
    /// Call site where the engine asks whether a new file structure comes with geometry (`rays_turns.rs`).
    pub(crate) const COMES_WITH: usize = 0x29_301D;
    pub(crate) const COMES_WITH_CALL: [u8; 5] = [0xE8, 0xCE, 0x5E, 0x07, 0x00];
    pub(crate) const HAS_GEOMETRY: usize = 0x30_8EF0;
}

slots! { O_MEMORY O_MEMORY_BACK O_FILE O_GONE O_STRETCH }

thread_local! {
    /// The engine takes the stretch it deals out by itself.
    static STRETCH: Cell<bool> = const { Cell::new(false) };
    /// What became of the new file structure the engine is currently admitting (`comes_with`).
    static TURN: Cell<Option<Turn>> = const { Cell::new(None) };
}

/// Whether a new structure of a file comes into the frame.
#[derive(Clone, Copy)]
enum Turn {
    Comes,
    /// Deferred to a later frame; carries the saved `FILES_NEW_MOST` value to restore on exit.
    Waits(u32),
}

fn put<T>(at: usize, value: T) {
    // SAFETY: the callers': a field or variable of the engine's, on a thread that may write it.
    unsafe { (at as *mut T).write_unaligned(value) };
}

/// Memory for a structure: how much, and whether from the heap for everything (else a piece of the engine's own stretch).
extern "system" fn memory(bytes: u64, of_heap: u8) -> u64 {
    let Some(s) = STATE.get() else { return 0 };
    let rays = &s.r.rays;
    if of_heap != 0 {
        let at = if STRETCH.get() { rays.take_stretch(bytes) } else { rays.take(bytes) };
        return at.unwrap_or_else(|| {
            s.r.why("no memory for a structure");
            0
        });
    }
    if let Some(at) = rays.instead_of_piece(bytes) {
        return at;
    }
    let at = original!(O_MEMORY, fn(u64, u8) -> u64, bytes, of_heap);
    if at == 0 || rays.piece(at, bytes) {
        return at;
    }
    s.r.why("no memory behind a structure");
    original!(O_MEMORY_BACK, fn(u64) -> (), at);
    0
}

/// It is given back.
extern "system" fn memory_back(at: u64) {
    if at != 0 && STATE.get().is_some_and(|s| s.r.rays.given_back(at, "given back")) {
        return;
    }
    original!(O_MEMORY_BACK, fn(u64) -> (), at);
}

/// The engine makes the stretch out of which it deals memory for structures by itself.
extern "system" fn stretch(bytes: u64) {
    STRETCH.set(true);
    original!(O_STRETCH, fn(u64) -> (), bytes);
    STRETCH.set(false);
    tracing::info!("PC renderer: the engine has {} MiB for structures it makes itself", bytes >> 20);
}

/// The API's answer to how big a structure gets: the device, the description, a stream of it (none here), where the answer goes.
pub(in crate::render) extern "system" fn sizes(_: usize, description: usize, _: usize, to: *mut [u64; 3]) {
    let mut answer = [0; 3];
    // SAFETY: the engine's description, alive for the call.
    listening("a structure's sizes", |s| answer = unsafe { s.r.rays.sizes_of(description) });
    // SAFETY: the engine's room for the answer.
    unsafe { to.write_unaligned(answer) };
}

/// A structure of one of the game's files is there: the engine's own function has written down where it is (its entry, which it returns).
#[allow(clippy::too_many_arguments, reason = "the engine's")]
extern "system" fn of_file(
    a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64, h: u64, i: u64, j: u64, k: u64, l: u64, m: u64, n: u64, o: u64, p: u64, q: u64, r: u64, s: u64, t: u64, u: u64,
) -> usize {
    // SAFETY: the engine's variables, on the thread that fills them.
    let before = STATE.get().map(|s| unsafe { s.used() });
    let entry = original!(
        O_FILE,
        fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> usize,
        a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, t, u
    );
    if let Some((s, before)) = STATE.get().zip(before) {
        // SAFETY: as above.
        unsafe { s.turned(before, entry) };
    }
    // SAFETY: an entry of the engine's, which this thread has just written.
    listening("a file's structure", |s| unsafe { s.of_file(entry) });
    entry
}

/// Whether a new file structure comes with geometry; deferred ones temporarily zero `FILES_NEW_MOST`
/// so the engine skips them cleanly until a later frame.
extern "system" fn comes_with(file: usize) -> u8 {
    let Some(s) = STATE.get() else { return 0 };
    // SAFETY: the engine's own function and variables on the thread that fills them.
    unsafe {
        let with = std::mem::transmute::<usize, extern "system" fn(usize) -> u8>(s.base + place::HAS_GEOMETRY)(file);
        if with != 0 {
            s.takes_turns(file);
        }
        with
    }
}

/// Structures nobody uses any more are given back, list by list.
extern "system" fn gone(list: u32) {
    // SAFETY: the engine's own call, before it empties the list.
    listening("structures' end", |s| unsafe {
        s.how_full();
        s.gone(list);
    });
    original!(O_GONE, fn(u32) -> (), list);
}

/// In place of the copy of a file's structure into memory the engine has taken for it. Ours is built there from the geometry instead.
extern "system" fn bytes_copied(to: usize, from: usize, bytes: usize) -> usize {
    let ours = STATE.get().is_some_and(|s| s.r.rays.holds(to as u64) || s.r.rays.holds(from as u64));
    if ours {
        // (The entry forgets where the first one was.)
        listening("a file's structure", |s| {
            s.r.rays.given_back(from as u64, "copied away");
        });
    } else {
        // SAFETY: the engine's own copy.
        unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, bytes) };
    }
    to
}

/// The bytes the engine counts of an entry in each frame it is in.
fn counted_as(of_file: u64, bytes: u32, own: u64) -> u64 {
    (if of_file != 0 { bytes.into() } else { 0 }) + (own & 0xffff_ffff_ffff)
}

/// An instance's flags for the API, from the engine's: seen from both sides, or which side is the front; nothing or everything of it is
/// opaque. (The engine has one more, for a way through structures only the console's builder makes.)
extern "system" fn instance_flags(of: u32) -> u64 {
    let side = if of & 4 != 0 { 1 } else { u64::from(of >> 2 & 2) };
    side | if of & 1 != 0 { 4 } else { u64::from(of << 2 & 8) }
}

impl State {
    /// The bytes of a structure in a file are of no use here. The entry names memory of ours in place of where they would be unpacked, and
    /// the engine has it "unpacked" there: built, from the geometry its record describes. One without a record is not there at all.
    ///
    /// Entries live in two tables: what a frame uses is moved over from the last one's, what stays behind is given back ([`State::gone`]).
    /// So an entry is known by what is in it; one that stands where another was says nothing about that one.
    ///
    /// # Safety
    /// `entry` is nothing or an entry of the engine's this thread may write.
    unsafe fn of_file(&self, entry: usize) {
        let rays = &self.r.rays;
        // SAFETY: the caller's.
        unsafe {
            if entry == 0 || get::<u32>(entry) >> 9 & 1 == 0 || rays.holds(get(entry + 0x20)) {
                return;
            }
            let record = get::<usize>(entry + 0x28);
            if record == 0 {
                self.r.why("a structure of a file without its geometry");
            }
            let at = if record == 0 { None } else { rays.take(rays.sizes_of(record + 0x28)[0]) };
            put(entry + 0x20, at.unwrap_or(0));
            if at.is_none() {
                put(entry + 0x18, 0u64);
            }
        }
    }

    /// The bytes of structures there is room for in a frame ([`keep_room`]).
    ///
    /// # Safety
    /// The engine's variables.
    unsafe fn most(&self) -> u64 {
        // SAFETY: the caller's.
        unsafe {
            let most = get::<u64>(self.base + place::BYTES_MOST);
            if ROOM_IS_KEPT.load(Relaxed) { most } else { most.saturating_sub(get(self.base + place::BYTES_GOING)) }
        }
    }

    /// How many materials and how many bytes the frame has so far.
    ///
    /// # Safety
    /// The engine's variables.
    unsafe fn used(&self) -> (u16, u64) {
        // SAFETY: the caller's.
        unsafe { (get(self.base + place::MATERIALS_USED), get(self.base + place::BYTES_COUNTED)) }
    }

    /// The engine is about to check whether one more new file structure may enter the frame.
    ///
    /// # Safety
    /// The engine's variables, on the thread that fills them.
    unsafe fn takes_turns(&self, file: usize) {
        // SAFETY: the caller's.
        unsafe {
            if !self.r.rays.waits(file, self.most()) {
                TURN.set(Some(Turn::Comes));
                return;
            }
            let new_most = self.base + place::FILES_NEW_MOST;
            TURN.set(Some(Turn::Waits(get(new_most))));
            put(new_most, 0u32);
        }
    }

    /// Reconciles `FILES_NEW_MOST` / `MATERIALS_USED` or accounts for bytes of an admitted file structure.
    ///
    /// # Safety
    /// As [`State::takes_turns`].
    unsafe fn turned(&self, before: (u16, u64), entry: usize) {
        match TURN.take() {
            None => {}
            // SAFETY: the caller's.
            Some(Turn::Comes) if entry != 0 => self.r.rays.came(unsafe { counted_as(get(entry + 0x20), get(entry + 0x38), get(entry + 0x40)) }),
            Some(Turn::Comes) => {}
            Some(Turn::Waits(new_most)) => {
                put(self.base + place::FILES_NEW_MOST, new_most);
                put(self.base + place::MATERIALS_USED, before.0);
            }
        }
    }

    /// Records end-of-frame RTAS budget fullness and advances [`Turns`].
    ///
    /// # Safety
    /// The engine's variables.
    unsafe fn how_full(&self) {
        // SAFETY: the caller's.
        unsafe {
            self.r.rays.full([get::<u64>(self.base + place::BYTES_COUNTED), self.most()]);
        }
    }

    /// # Safety
    /// A list of the engine's, which this thread is about to empty.
    unsafe fn gone(&self, list: u32) {
        let list = self.base + place::LISTS_GONE + 16 * list as usize;
        // SAFETY: the caller's.
        unsafe {
            let (count, all) = (get::<u32>(list), get::<usize>(list + 4));
            for one in (0..count as usize).map(|i| all + place::GONE * i) {
                // (The engine gives back memory of its own itself; a file's belongs to the file.)
                if get::<u32>(one) & 1 != 0 && self.r.rays.given_back(get(one + 0x10), "its file is gone") {
                    put(one + 0x10, 0u64);
                }
            }
        }
    }
}

/// So many of the engine's things in a row.
///
/// # Safety
/// They are there, for as long as the call of the engine's lasts.
unsafe fn row<'a, T>(at: *const T, count: u32) -> &'a [T] {
    if at.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(at, count as usize) }
}

/// The engine builds structures: their records, where they go, for each whether it is there already, how many; memory for the builder's notes
/// (ours come with the recorder); whether they are of geometry.
///
/// # Safety
/// The engine's own call.
unsafe fn builds(r: &mut Recorder, records: *const usize, to: *const u64, again: *const u8, count: u32, bottoms: u8) {
    // SAFETY: the caller's; variables of the engine's.
    unsafe {
        if bottoms == 0
            && let Some(s) = STATE.get()
        {
            // The records of structures of instances are made anew each frame, in one half of their memory and then the other.
            let half = !get::<u32>(s.base + place::TRANSIENT_HALF) & 1;
            put(s.base + place::TRANSIENT_HALF, half);
            put(s.base + place::TRANSIENT + 8 * half as usize, 0u64);
        }
        r.build(row(records, count), row(to, count), if bottoms == 0 { &[] } else { row(again, count) });
    }
}

own! {
    build(b: usize, records: *const usize, to: *const u64, again: *const u8, count: u32, _notes: u64, _bytes: u64, bottoms: u8) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| builds(r, records, to, again, count, bottoms);
    async_build(b: usize, records: *const usize, to: *const u64, again: *const u8, count: u32, _notes: u64, _bytes: u64, bottoms: u8) of b.wrapping_sub(COMPUTE_BLOCK), true, |r| builds(r, records, to, again, count, bottoms);
    make_small(b: usize, from: *const u64, to: *const u64, count: u32) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| r.make_small(row(from, count), row(to, count));
    async_make_small(b: usize, from: *const u64, to: *const u64, count: u32) of b.wrapping_sub(COMPUTE_BLOCK), true, |r| r.make_small(row(from, count), row(to, count));
    unpack(b: usize, _from: *const u64, to: *const u64, records: *const usize, count: u32) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| r.unpack(row(to, count), row(records, count));
    async_unpack(b: usize, _from: *const u64, to: *const u64, records: *const usize, count: u32) of b.wrapping_sub(COMPUTE_BLOCK), true, |r| r.unpack(row(to, count), row(records, count));
}

pub(super) fn hooks() -> Vec<Hook> {
    use entry::*;
    table! {
        0x249_0110 RBP_R15_R14 build;
        0x249_08F0 R15_R14_R13 make_small;
        0x249_0A20 R15_R14_R13 unpack;
        0xFE_4E50 RBP_R15_R14 async_build;
        0xBD_96A0 R15_R14_R13 async_make_small;
        0xEA_6C60 R15_R14_R13 async_unpack;

        0x7_5440 WHICH_HEAP memory O_MEMORY;
        0xBF_AFB0 RSI_20 memory_back O_MEMORY_BACK;
        0x5B1_A6E0 RSI_RDI_RBX_30 stretch O_STRETCH;
        0x29_1A00 RBP_R15_R14 of_file O_FILE;
        0xBF_AEA0 R15_R14_RSI gone O_GONE;
        0x55A_CEB0 FLAGS instance_flags;
    }
}

static ROOM_IS_KEPT: AtomicBool = AtomicBool::new(false);

fn rays_steady_enabled() -> bool {
    let off = |name: &str| {
        std::env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false" | "no"))
    };
    !off("LARP_PC_RAYS_STEADY") && !off("CLANCY_NATIVE_RAYS_STEADY")
}

/// Prevents the engine from shrinking its RTAS budget by pending-free file structures (`LARP_PC_RAYS_STEADY=0` disables).
///
/// # Safety
/// As [`super::install`].
unsafe fn keep_room(base: usize) -> Result<(), String> {
    // All or none: a half-patched budget would be worse than either.
    // SAFETY: the caller's: bytes of the image's code.
    if let Some((at, _)) = place::GOING_TAKEN_OFF.iter().find(|(at, was)| unsafe { get::<[u8; 7]>(base + at) } != *was) {
        return Err(format!("other code at +{at:#x}"));
    }
    for (at, was) in &place::GOING_TAKEN_OFF {
        // SAFETY: as above, and nothing of the engine's runs yet.
        unsafe { larp_loader::patch(base + at, was, &[0x0F, 0x1F, 0x80, 0, 0, 0, 0]) }.map_err(|e| e.to_string())?;
    }
    ROOM_IS_KEPT.store(true, Relaxed);
    Ok(())
}

/// What is changed besides whole functions: the import, steady RTAS room, file turns gate, and the one copy.
///
/// # Safety
/// As [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: the caller's: the image's table of imports, and calls in its code.
    unsafe {
        if rays_steady_enabled() {
            match keep_room(base) {
                Ok(()) => tracing::info!("PC renderer: RTAS budget stays steady across pending frees (LARP_PC_RAYS_STEADY=0 disables)"),
                Err(why) => tracing::warn!("PC renderer: RTAS steady-room patch skipped: {why}"),
            }
        }
        if super::super::rays::new_ones_wait() {
            match larp_loader::call_site(base + place::COMES_WITH, &place::COMES_WITH_CALL, comes_with as *const () as usize) {
                Ok(()) => tracing::info!("PC renderer: RTAS file turns gate installed (LARP_PC_RAYS_TURNS=0 disables)"),
                Err(why) => tracing::warn!("PC renderer: new structures of files do not wait for room: {why}"),
            }
        }
        super::super::rays::bvh_mem_eh::install(base, instance_flags);
        let was: [u8; 8] = get(base + place::SIZES);
        larp_loader::patch(base + place::SIZES, &was, &(sizes as *const () as usize).to_le_bytes()).map_err(|e| format!("the import of a structure's sizes: {e}"))?;
        larp_loader::call_site(base + place::BYTES_COPIED, &place::BYTES_COPIED_CALL, bytes_copied as *const () as usize)
            .map_err(|e| format!("the copy of a file's structure: {e}"))
    }
}

/// (An engine's description of a structure is the API's.)
const _: () = assert!(size_of::<Inputs>() == 24);
