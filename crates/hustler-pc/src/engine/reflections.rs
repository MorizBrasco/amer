// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The light that surfaces give back, as Ray Reconstruction wants it (nothing here is in place without that): traced for every point of the picture, as
//! at the engine's finest quality of it. No console has that one, so nobody saw what is wrong with it there:
//!
//! - How it gets onto the picture. There are two ways: as it is, or through a program that makes something of half the picture's size as large as the
//!   picture. A byte says which, and it says the second for every quality; at the finest that program then takes a whole picture for half of one. The byte
//!   follows the quality in use now: as it is where the quality's three shifts are nought, through the program elsewhere.
//! - Its tiles. There are two lists of them for the smaller pictures, and at the finest quality the beginning puts those of the second into the first as
//!   well: the first's own lie there, neither used nor given back. The end gives back what is in either, once too often. And a beginning at a quality
//!   that traces fewer points keeps what it finds in the first if it fits. So after a change from the finest down both lists were the same tiles, and
//!   light squares lay over cars, walls and glass until the game was closed. Before the beginning and before the end whoever is in both lists leaves the
//!   first, which gets back its own, or nothing if it never had any: then the beginning makes them, as at the start of the game. (That the end alone
//!   does not do it, and what does: Tempo's `rtrays.rs`, mhbzr; GPL-3.0.)
//! - With Ray Reconstruction every quality traces it for every point, for that wants each point's own ray, and rays of opaque surfaces look for what they
//!   hit among the structures at once instead of on the picture first. Each quality costs what the finest does then; its other numbers stay its own.
//!   (After Foxhound's beer 0.13.0.)
//!
//! (Found by sov87, aqu1nex and Nerr: larp-rt-ultra 2.0.0, GPL-3.0. After Fidelity's `ultra_reflections`.)
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::*};
use std::sync::{Mutex, PoisonError};

use larp_game::hooks::Function;

/// Once a frame, on the thread that draws, before the light is gathered. (`sr_frame_update()`)
const FRAME: Function = Function { rva: 0x22_AEE0, entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] };
/// Everything the light is gathered with is made anew. (`sr_init_reset(i64)`)
const RESET: Function = Function { rva: 0x1EE_A9E0, entry: &[0x55, 0x41, 0x57, 0x41, 0x56], rip_relative: &[] };
/// ... and is given back. (`SR_Destroy()`)
const END: Function = Function { rva: 0x358_D170, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] };

/// The quality in use (an i32, 0 to 3), which the reset writes.
const IN_USE: usize = 0x6B4_DEF4;
/// How the light gets onto the picture (a byte): 0 as it is, 1 through the program that makes it larger.
const WAY: usize = 0x6B4_DF58;
/// The table of the qualities, a row for each; in it from +0x20 on three shifts (i32), nought where the light is traced for every point.
const TABLE: usize = 0x6B4_D760;
const ROW: usize = 0x100;
const SHIFTS: usize = 0x20;
/// Where the rays of opaque surfaces are asked whether they look on the picture first (`setae al`), and "no" for an answer (`mov al, 0; nop`).
const STEPS: usize = 0x359_2879;
const STEPS_HAS: [u8; 3] = [0x0F, 0x93, 0xC0];
const STEPS_NONE: [u8; 3] = [0xB0, 0x00, 0x90];
/// Lists of three tiles each (memory, and what shows it): the first, and the second, whose tiles are in the first too at the finest quality.
const LISTS: [(usize, usize); 2] = [(0x876_E640, 0x876_E680), (0x876_E660, 0x876_E6A0)];
/// The first of each two lists, as a quality that traces fewer points had made it; 0: not known.
type Own = [[u64; 3]; 2];
static OWN: Mutex<Own> = Mutex::new([[0; 3]; 2]);

static BASE: AtomicUsize = AtomicUsize::new(0);
static FRAME_WAS: AtomicUsize = AtomicUsize::new(0);
static RESET_WAS: AtomicUsize = AtomicUsize::new(0);
static END_WAS: AtomicUsize = AtomicUsize::new(0);

type Theirs = extern "system" fn(usize, usize, usize, usize) -> u64;

/// # Safety
/// The program of this build is mapped at `base`, or a test's stand-in for it, and there is a `T` at `rva`.
unsafe fn get<T: Copy>(base: usize, rva: usize) -> T {
    // SAFETY: by contract.
    unsafe { ((base + rva) as *const T).read_volatile() }
}

/// # Safety
/// As for [`get`], and nobody else writes it now.
unsafe fn put<T: Copy>(base: usize, rva: usize, value: T) {
    // SAFETY: by contract.
    unsafe { ((base + rva) as *mut T).write_volatile(value) }
}

/// The way for a quality with these shifts; none: there is no such quality.
fn way(shifts: Option<[i32; 3]>) -> u8 {
    u8::from(shifts != Some([0; 3]))
}

/// The light takes the way its quality needs. (What the time of day does to it writes the byte too.) `true`: as it is, and traced for every point, so each
/// has its own.
///
/// # Safety
/// As for [`get`].
unsafe fn follow(base: usize) -> bool {
    // SAFETY: by contract; the engine's own numbers.
    unsafe {
        let quality: i32 = get(base, IN_USE);
        let shifts = (0..4).contains(&quality).then(|| get::<[i32; 3]>(base, TABLE + quality as usize * ROW + SHIFTS));
        let want = way(shifts);
        if get::<u8>(base, WAY) != want {
            put(base, WAY, want);
        }
        want == 0
    }
}

/// Every quality traces for every point, and nothing looks on the picture first. All of it or nothing.
///
/// # Safety
/// See [`super::install`].
unsafe fn every_point(base: usize) -> Result<(), String> {
    const ONES: [u8; 12] = [1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
    let rows = [0, 1, 2].map(|quality| TABLE + quality * ROW + SHIFTS);
    // SAFETY: by contract; numbers and code of the engine's that nobody uses yet.
    unsafe {
        if let Some(at) = rows.into_iter().find(|&at| get::<[u8; 12]>(base, at) != ONES).or_else(|| (get::<[u8; 3]>(base, STEPS) != STEPS_HAS).then_some(STEPS)) {
            return Err(format!("the engine: for how many points light is traced at +{at:#x} is another"));
        }
        for at in rows {
            super::change(base, at, &ONES, &[0; 12], "for how many points light is traced")?;
        }
        let ssr_first = std::env::var("LARP_RT_SSR_FIRST")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
        if !ssr_first {
            super::change(base, STEPS, &STEPS_HAS, &STEPS_NONE, "where rays look first")?;
        }
        if ssr_first {
            tracing::info!("the light that surfaces give back: HYBRID SSR->RT enabled (LARP_RT_SSR_FIRST=1) at full Ray Reconstruction resolution");
        } else {
            tracing::info!("the light that surfaces give back: traced for every point of the picture at every quality of it, for Ray Reconstruction");
        }
    }
    Ok(())
}

/// How much smaller than the picture the reflections of the quality in use are: a point has the ray at its place shifted right by so much (0 or 1).
/// `None`: the engine is not at one yet, or it is one nobody knows.
pub(crate) fn shift() -> Option<u32> {
    let base = BASE.load(Acquire);
    // SAFETY: the engine's own numbers, in the program that is mapped there.
    (base != 0).then(|| unsafe { shift_at(base) })?
}

/// # Safety
/// As for [`get`].
unsafe fn shift_at(base: usize) -> Option<u32> {
    // SAFETY: by contract.
    unsafe {
        let quality: i32 = get(base, IN_USE);
        let shift = (0..4).contains(&quality).then(|| get::<i32>(base, TABLE + quality as usize * ROW + SHIFTS))?;
        matches!(shift, 0 | 1).then_some(shift as u32)
    }
}

/// Whoever is in both lists leaves the first, which gets back its own; what is its own is kept in mind. How many left.
fn apart(first: &mut [u64; 3], second: &[u64; 3], own: &mut [u64; 3]) -> usize {
    let mut left = 0;
    for ((a, b), own) in first.iter_mut().zip(second).zip(own) {
        if *a == 0 {
            continue;
        }
        if a == b {
            *a = *own;
            left += 1;
        } else {
            *own = *a;
        }
    }
    left
}

/// The same for the engine's lists.
///
/// # Safety
/// As for [`put`]: what makes the lists or gives them back is about to begin, on this thread.
unsafe fn all_apart(base: usize, own: &mut Own) -> usize {
    let mut left = 0;
    for ((first, second), own) in LISTS.into_iter().zip(own) {
        // SAFETY: by contract.
        unsafe {
            let mut list = get::<[u64; 3]>(base, first);
            let n = apart(&mut list, &get(base, second), own);
            if n > 0 {
                put(base, first, list);
            }
            left += n;
        }
    }
    left
}

/// Everything the light is gathered with is about to be made anew, at a quality nobody but the engine knows yet. How many tiles left the first list: none
/// where every quality traces for every point ([`every_point`]), for then no list needs tiles of its own.
///
/// # Safety
/// As for [`all_apart`].
unsafe fn before_reset(base: usize, own: &mut Own) -> usize {
    // SAFETY: by contract; the engine's table.
    unsafe {
        follow(base);
        let smaller = (0..4).any(|quality| get::<[i32; 3]>(base, TABLE + quality * ROW + SHIFTS) != [0; 3]);
        if smaller { all_apart(base, own) } else { 0 }
    }
}

extern "system" fn frame(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the engine's own numbers, on the thread it uses them on; and the function whose place this took, with what it was given.
    unsafe {
        crate::render::reflections(follow(BASE.load(Acquire)));
        std::mem::transmute::<usize, Theirs>(FRAME_WAS.load(Acquire))(a, b, c, d)
    }
}

extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    static SAID: AtomicU8 = AtomicU8::new(0);
    let base = BASE.load(Acquire);
    // SAFETY: as in [`frame`].
    unsafe {
        let left = before_reset(base, &mut OWN.lock().unwrap_or_else(PoisonError::into_inner));
        if left > 0 && SAID.fetch_update(Relaxed, Relaxed, |n| (n < 4).then_some(n + 1)).is_ok() {
            tracing::info!("the light that surfaces give back: {left} tiles were in two lists, as the finest quality has them, and left the first");
        }
        let done = std::mem::transmute::<usize, Theirs>(RESET_WAS.load(Acquire))(a, b, c, d);
        // (Now it says which quality is in use.)
        follow(base);
        done
    }
}

extern "system" fn end(a: usize, b: usize, c: usize, d: usize) -> u64 {
    let base = BASE.load(Acquire);
    // (What is given back is nobody's own any more.)
    let mut own = std::mem::take(&mut *OWN.lock().unwrap_or_else(PoisonError::into_inner));
    // SAFETY: as in [`frame`]: lists the engine is about to give back, on this thread.
    unsafe {
        all_apart(base, &mut own);
        std::mem::transmute::<usize, Theirs>(END_WAS.load(Acquire))(a, b, c, d)
    }
}

extern "system" fn tiles_only_reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    static SAID: AtomicU8 = AtomicU8::new(0);
    let base = BASE.load(Acquire);
    // SAFETY: as in [`reset`], without modifying `WAY` or `every_point` when Ray Reconstruction is off.
    unsafe {
        let left = all_apart(base, &mut OWN.lock().unwrap_or_else(PoisonError::into_inner));
        if left > 0 && SAID.fetch_update(Relaxed, Relaxed, |n| (n < 4).then_some(n + 1)).is_ok() {
            tracing::info!("the light that surfaces give back: {left} tiles were in two lists, as the finest quality has them, and left the first");
        }
        std::mem::transmute::<usize, Theirs>(RESET_WAS.load(Acquire))(a, b, c, d)
    }
}

/// Installs only the reflection-tile separation hooks (`RESET` & `END`) when Ray Reconstruction is off,
/// preventing corrupted tile squares after switching down from Ultra GI without touching RR settings.
///
/// # Safety
/// See [`super::install`]. Must never be called alongside [`install`].
pub(super) unsafe fn install_tiles_only(base: usize) -> Result<(), String> {
    let ours = [
        (&END, end as *const () as usize, &END_WAS, "the end of what gathers the light"),
        (&RESET, tiles_only_reset as *const () as usize, &RESET_WAS, "the beginning of what gathers the light"),
    ];
    for (f, .., what) in &ours {
        // SAFETY: by contract; the first bytes of a function of the engine's.
        let there = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if there != f.entry {
            return Err(format!("the engine: {what} at +{:#x} is other code: {there:02x?}", f.rva));
        }
    }
    BASE.store(base, Release);
    for (f, ours, was, what) in ours {
        // SAFETY: by contract; both hand on what they were given.
        unsafe { super::before(base, f, ours, was, what)? };
    }
    Ok(())
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let ours = [
        (&END, end as *const () as usize, &END_WAS, "the end of what gathers the light"),
        (&RESET, reset as *const () as usize, &RESET_WAS, "the beginning of what gathers the light"),
        (&FRAME, frame as *const () as usize, &FRAME_WAS, "the light of a frame"),
    ];
    // All three or none.
    for (f, .., what) in &ours {
        // SAFETY: by contract; the first bytes of a function of the engine's.
        let there = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if there != f.entry {
            return Err(format!("the engine: {what} at +{:#x} is other code: {there:02x?}", f.rva));
        }
    }
    BASE.store(base, Release);
    for (f, ours, was, what) in ours {
        // SAFETY: by contract; all three hand on what they were given.
        unsafe { super::before(base, f, ours, was, what)? };
    }
    // (Once for the whole run: a frame that Super Resolution makes in its place does not change the sizes of anything.)
    // SAFETY: by contract.
    unsafe { every_point(base) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The engine is at a quality for as long as this lives, for tests of others.
    pub(crate) struct At(Stand);

    impl At {
        pub(crate) fn quality(quality: i32) -> At {
            let mut at = At(Stand::new());
            // SAFETY: this test's own memory.
            unsafe { put(at.0.base(), IN_USE, quality) };
            BASE.store(at.0.base(), Release);
            at
        }
    }

    impl Drop for At {
        fn drop(&mut self) {
            BASE.store(0, Release);
        }
    }

    /// A stand-in for the program, whose numbers lie far in.
    struct Stand(Vec<u64>);

    impl Stand {
        fn new() -> Stand {
            let mut stand = Stand(vec![0; 0x876_F000 / 8]);
            let base = stand.base();
            for quality in 0..4 {
                let shift = i32::from(quality < 3);
                // SAFETY: this test's own memory.
                unsafe { put(base, TABLE + quality * ROW + SHIFTS, [shift; 3]) };
            }
            // SAFETY: as above.
            unsafe {
                put(base, WAY, 1u8);
            }
            stand
        }

        fn base(&mut self) -> usize {
            self.0.as_mut_ptr() as usize
        }
    }

    #[test]
    fn the_light_comes_as_it_is_only_where_it_is_traced_for_every_point() {
        assert_eq!([Some([0; 3]), Some([1; 3]), Some([0, 0, 1]), None].map(way), [0, 1, 1, 1]);
        let mut stand = Stand::new();
        let base = stand.base();
        for (quality, want) in [(3, 0u8), (2, 1), (3, 0), (0, 1), (-1, 1), (4, 1)] {
            // SAFETY: this test's own memory.
            unsafe {
                put(base, IN_USE, quality);
                assert_eq!(follow(base), want == 0);
                assert_eq!(get::<u8>(base, WAY), want, "{quality}");
                assert_eq!(shift_at(base), (0..4).contains(&quality).then_some(u32::from(want)), "{quality}");
            }
        }
    }

    #[test]
    fn with_ray_reconstruction_every_point_has_light_of_its_own_at_every_quality() {
        let mut stand = Stand::new();
        let base = stand.base();
        // SAFETY: this test's own memory.
        unsafe {
            // Other code than expected: nothing changes.
            assert!(every_point(base).is_err());
            put(base, IN_USE, 0);
            assert!(!follow(base));
            put(base, STEPS, STEPS_HAS);
            every_point(base).unwrap();
            assert_eq!(get::<[u8; 3]>(base, STEPS), STEPS_NONE);
            for quality in 0..4 {
                put(base, IN_USE, quality);
                assert!(follow(base) && get::<u8>(base, WAY) == 0, "{quality}");
            }
            // The other numbers of a row stay.
            assert_eq!((get::<i32>(base, TABLE + SHIFTS - 4), get::<i32>(base, TABLE + SHIFTS + 12)), (0, 0));
        }
    }

    #[test]
    fn whoever_is_in_both_lists_leaves_the_first_which_gets_back_its_own() {
        let (mut first, mut own) = ([0x10, 0x20, 0], [0; 3]);
        assert_eq!((apart(&mut first, &[0x10, 0x30, 0], &mut own), first, own), (1, [0, 0x20, 0], [0, 0x20, 0]));
        assert_eq!((apart(&mut first, &[0x11, 0x21, 0x31], &mut own), first, own), (0, [0, 0x20, 0], [0, 0x20, 0]));
        let mut first = [0x11, 0x21, 0x31];
        assert_eq!((apart(&mut first, &[0x11, 0x21, 0x31], &mut own), first, own), (3, [0, 0x20, 0], [0, 0x20, 0]));
    }

    /// The engine's part, as far as it is known: a beginning makes the tiles that are missing, and at the finest quality puts the second list's into the
    /// first; the end gives back what is in either.
    struct Engine {
        stand: Stand,
        own: Own,
        made: u64,
        there: Vec<u64>,
    }

    impl Engine {
        fn new() -> Engine {
            Engine { stand: Stand::new(), own: Own::default(), made: 0, there: Vec::new() }
        }

        fn lists(&mut self) -> [[[u64; 3]; 2]; 2] {
            let base = self.stand.base();
            // SAFETY: this test's own memory.
            LISTS.map(|(first, second)| unsafe { [get(base, first), get(base, second)] })
        }

        fn begins(&mut self, finest: bool) -> usize {
            let base = self.stand.base();
            // SAFETY: as above.
            unsafe {
                let left = before_reset(base, &mut self.own);
                for (first, second) in LISTS {
                    for (list, wanted) in [(second, true), (first, !finest)] {
                        let mut tiles = get::<[u64; 3]>(base, list);
                        for tile in tiles.iter_mut().filter(|tile| wanted && **tile == 0) {
                            self.made += 1;
                            *tile = self.made;
                            self.there.push(self.made);
                        }
                        put(base, list, tiles);
                    }
                    if finest {
                        put(base, first, get::<[u64; 3]>(base, second));
                    }
                }
                left
            }
        }

        fn ends(&mut self) {
            let base = self.stand.base();
            // SAFETY: as above.
            unsafe { all_apart(base, &mut std::mem::take(&mut self.own)) };
            for tile in self.lists().into_iter().flatten().flatten().filter(|tile| *tile != 0) {
                let at = self.there.iter().position(|there| *there == tile).expect("given back once");
                self.there.swap_remove(at);
            }
            for list in LISTS.iter().flat_map(|&(first, second)| [first, second]) {
                // SAFETY: as above.
                unsafe { put(base, list, [0u64; 3]) };
            }
        }
    }

    #[test]
    fn at_the_smaller_qualities_no_tile_is_in_two_lists_whatever_was_before() {
        // The game begins at the finest quality, or at a smaller one; how many leave the first list at each beginning.
        for run in [&[(true, 0), (true, 6), (false, 6), (true, 0), (false, 6), (false, 0)][..], &[(false, 0), (true, 0), (true, 6), (false, 6), (false, 0)]] {
            let mut engine = Engine::new();
            for &(finest, left) in run {
                assert_eq!(engine.begins(finest), left);
                for [first, second] in engine.lists() {
                    assert!(first.iter().chain(&second).all(|tile| *tile != 0));
                    assert_eq!(first.iter().zip(&second).filter(|(a, b)| a == b).count(), if finest { 3 } else { 0 });
                }
            }
            // Never more than both lists' tiles, and all of them are given back.
            assert_eq!(engine.there.len(), 12);
            engine.ends();
            assert_eq!(engine.there, []);
            // And another start of it all, from the finest quality.
            engine.begins(false);
            engine.begins(true);
            engine.ends();
            assert_eq!((engine.there.len(), engine.own), (0, Own::default()));
        }
    }

    #[test]
    fn with_ray_reconstruction_the_lists_stay_as_the_engine_has_them() {
        let mut engine = Engine::new();
        let base = engine.stand.base();
        // SAFETY: this test's own memory.
        unsafe {
            put(base, STEPS, STEPS_HAS);
            every_point(base).unwrap();
        }
        assert_eq!([(); 3].map(|()| engine.begins(true)), [0; 3]);
        assert_eq!((engine.own, engine.there.len()), (Own::default(), 6));
        engine.ends();
        assert_eq!(engine.there, []);
    }
}
