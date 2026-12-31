// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A vehicle's list of extra positions, kept short enough for the title's buffer: the crash on leaving a long pause.
//!
//! The title's update of a vehicle's detail (title+0x3D43BD0) measures the distance from each camera to the vehicle and to
//! every position of a list the vehicle keeps, and writes the distances to an array of 256 floats on its stack without a
//! look at its end (title+0x51ECE45, title+0x51ECF70). Another function (title+0x314B2A0) adds a position to that list in
//! every frame, without a limit and also if it is the same as before, and only the update empties it. In the pause menu the
//! frames go on and the update does not: after some seconds the list has hundreds of entries, nearly all equal, and the
//! next update writes over its saved registers and its return address.
//!
//! The function that adds goes through a stub first. Once the list has [`MOST`] entries it is thinned to the latest ones
//! that differ, at most one fewer, and then the title adds its own. The update is not touched.
//!
//! From PengVIn by PengVIn (`vehicle_lod_distances.rs`, 789ee140, GPL-3.0-or-later). Brought to this engine by Suspect on
//! 2026-12-25, with a switch. Changed: the stub takes the count from the helper's answer, which makes it six bytes shorter
//! (a stub of ours has 48), and the limit is the one for the six cameras the title has room for, whatever their number
//! now. `LARP_PC_GAME_GUARDS=0` leaves the title's code as it is.
//!
//! Taken from Suspect Native 3.1.1 (github.com/DKSus17/Suspect, GPL-3.0-or-later).
//! From Suspect Classic (`apps/suspect/src/vehicle_lod_distances.rs`), where the title is the game, on 2026-12-28.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::engine::title_code::{self, Site};

/// Before an entry is added: `mov rdx, [rsp+40h]; mov eax, [rbp+4CCh]; cmp eax, [rbp+4C8h]; jne title+0x314BF57`. The
/// title grows the list when it does not jump.
const ADD: Site = Site {
    at: 0x314_BC8F,
    bytes: &[
        0x48, 0x8B, 0x54, 0x24, 0x40, 0x8B, 0x85, 0xCC, 0x04, 0x00, 0x00, 0x3B, 0x85, 0xC8, 0x04, 0x00, 0x00, 0x0F, 0x85, 0xB1,
        0x02, 0x00, 0x00,
    ],
};
/// Of those, the load of the count and its comparison, which the call of the stub replaces. No branch goes to the second:
/// the only one near (title+0x314BC62) goes to the `mov rdx` before.
const COUNT_AND_COMPARE: std::ops::Range<usize> = 5..17;
/// Where the entry is written: `mov rdi, [rbp+4D0h]`, the count up by one, and 21 bytes to `rdi + count * 32`.
const STORE: Site = Site {
    at: 0x314_BF57,
    bytes: &[
        0x48, 0x8B, 0xBD, 0xD0, 0x04, 0x00, 0x00, 0x8D, 0x48, 0x01, 0x89, 0xC0, 0x89, 0x8D, 0xCC, 0x04, 0x00, 0x00, 0x48, 0x8B,
        0x8C, 0x24, 0xC8, 0x00, 0x00, 0x00, 0x48, 0xC1, 0xE0, 0x05, 0xC5, 0xF8, 0x29, 0x3C, 0x07, 0xC5, 0xFA, 0x11, 0x74, 0x07,
        0x10, 0x88, 0x4C, 0x07, 0x14,
    ],
};
/// In the update, the head of its array on the stack: room for 100h.
const ARRAY: Site = Site { at: 0x3D4_3CE7, bytes: &[0x48, 0xC7, 0x84, 0x24, 0xB8, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00] };
/// In the update, `mov r12d, [rsi+4CCh]` and `mov r13, [rsi+4D0h]`: the same list.
const COUNT_READ: Site = Site { at: 0x3D4_3E00, bytes: &[0x44, 0x8B, 0xA6, 0xCC, 0x04, 0x00, 0x00] };
const ENTRIES_READ: Site = Site { at: 0x3D4_3E15, bytes: &[0x4C, 0x8B, 0xAE, 0xD0, 0x04, 0x00, 0x00] };
/// In the update, the test of how many cameras there are besides the first.
const CAMERAS: Site = Site { at: 0x3D4_4284, bytes: &[0x83, 0x3D, 0x19, 0x2D, 0xE1, 0x06, 0x00] };
/// In the update, `mov dword ptr [rsi+4CCh], 0`: the only place that empties the list.
const EMPTIED: Site = Site { at: 0x3D4_4BD4, bytes: &[0xC7, 0x86, 0xCC, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00] };
/// The two writes to the array that do not look at its end: for the first camera, and for each other one.
const FIRST_WRITE: Site = Site {
    at: 0x51E_CE45,
    bytes: &[0x41, 0x8B, 0x4E, 0x04, 0x8D, 0x41, 0x01, 0x41, 0x89, 0x46, 0x04, 0xC4, 0xC1, 0x7A, 0x11, 0x44, 0x8E, 0x08],
};
const OTHER_WRITE: Site = Site {
    at: 0x51E_CF70,
    bytes: &[0x41, 0x89, 0xC1, 0xFF, 0xC0, 0x41, 0x89, 0x46, 0x04, 0xC4, 0x81, 0x7A, 0x11, 0x6C, 0x8E, 0x08],
};
const SITES: [&Site; 9] = [&ADD, &STORE, &ARRAY, &COUNT_READ, &ENTRIES_READ, &CAMERAS, &EMPTIED, &FIRST_WRITE, &OTHER_WRITE];

/// The list in the vehicle: its count (u32), after its room, and the address of its entries.
const COUNT: usize = 0x4CC;
const ENTRIES: usize = 0x4D0;

/// The floats that fit in the update's array.
const FLOATS: usize = 0x100;
/// The most floats for one position: one for the first camera and one for each of the six others the title has room for.
const FLOATS_EACH: usize = 1 + 6;
/// The most entries the update can take, next to the vehicle's own position.
const MOST: usize = FLOATS / FLOATS_EACH - 1;
const _: () = assert!(MOST == 35 && (1 + MOST) * FLOATS_EACH <= FLOATS);

/// An entry: a position (16 bytes), a scale (4), a flag (1), and 11 bytes that the title does not write.
type Entry = [u8; 32];
const WRITTEN: usize = 21;

/// How often a list was thinned.
static THINNED: AtomicU64 = AtomicU64::new(0);

/// Moves the latest entries that differ to the front, in their order, at most `MOST - 1` of them, and says how many. The
/// list is longer than that.
fn keep_latest(entries: &mut [Entry]) -> usize {
    let mut kept: [Entry; MOST - 1] = [[0; 32]; MOST - 1];
    let mut n = 0;
    for entry in entries.iter().rev() {
        if kept[..n].iter().all(|k| k[..WRITTEN] != entry[..WRITTEN]) {
            kept[n] = *entry;
            n += 1;
            if n == kept.len() {
                break;
            }
        }
    }
    kept[..n].reverse();
    entries[..n].copy_from_slice(&kept[..n]);
    n
}

/// Makes room in a full list before the title adds an entry, and answers its count. The stub calls it.
///
/// # Safety
/// `vehicle` is what the title has in rbp at [`ADD`], whose list nothing else uses now.
unsafe extern "system" fn make_room(vehicle: *mut u8) -> u32 {
    // SAFETY: the title's own fields, which the code around the stub reads and writes; the entries are as many as the
    // count says.
    let (before, after) = unsafe {
        let count = vehicle.add(COUNT).cast::<u32>();
        let entries = vehicle.add(ENTRIES).cast::<*mut Entry>().read();
        let before = count.read();
        if (before as usize) < MOST || entries.is_null() {
            return before;
        }
        let after = keep_latest(std::slice::from_raw_parts_mut(entries, before as usize)) as u32;
        count.write(after);
        (before, after)
    };
    let thinned = THINNED.fetch_add(1, Relaxed) + 1;
    if title_code::to_say(thinned) {
        tracing::info!(
            "vehicle distances: a vehicle's list of positions was full and went from {before} to {after} entries ({thinned} times so \
             far; said at 1, 2, 4, 8, ...)"
        );
    }
    after
}

/// In place of `mov eax, [rbp+4CCh]; cmp eax, [rbp+4C8h]`: the same, after `make_room` when the list is full. Of the
/// registers a call may change the title needs only rdx afterwards, which is kept, and the stack is aligned at the site.
fn stub(make_room: usize) -> Vec<u8> {
    let mut stub = vec![0x8B, 0x85, 0xCC, 0x04, 0x00, 0x00]; // mov eax, [rbp+4CCh]
    stub.extend([0x83, 0xF8, MOST as u8]); // cmp eax, MOST
    stub.extend([0x72, 0]); // jb behind
    let from = stub.len();
    stub.push(0x52); // push rdx
    stub.extend([0x48, 0x83, 0xEC, 0x20]); // sub rsp, 20h
    stub.extend([0x48, 0x89, 0xE9]); // mov rcx, rbp
    stub.extend([0x48, 0xB8]); // mov rax, make_room
    stub.extend((make_room as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0]); // call rax: the count in eax
    stub.extend([0x48, 0x83, 0xC4, 0x20]); // add rsp, 20h
    stub.push(0x5A); // pop rdx
    stub[from - 1] = (stub.len() - from) as u8;
    stub.extend([0x3B, 0x85, 0xC8, 0x04, 0x00, 0x00]); // behind: cmp eax, [rbp+4C8h]
    stub.push(0xC3); // ret
    stub
}

/// Compares every site, and then puts the call of the stub where an entry is added.
///
/// # Safety
/// `base` is a mapped image that reaches past every site, and no title code runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by the contract.
    unsafe { title_code::compare(base, &SITES) }?;
    let stub = stub(make_room as *const () as usize);
    // SAFETY: two whole instructions, whose bytes were compared, entered by no branch but at the first; see `stub`.
    unsafe { larp_loader::call_stub(base + ADD.at + COUNT_AND_COMPARE.start, &ADD.bytes[COUNT_AND_COMPARE], &stub) }
        .map_err(|e| e.to_string())
}

/// Puts the guard in the image at `base`. Call before the title runs.
pub(super) fn install(base: usize) {
    title_code::guard(
        title_code::GUARDS,
        "vehicle distances",
        "leaving a long pause can end the game",
        // SAFETY: the mapped image of the build, before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry at x = `id`, with `rest` in the bytes the title does not write.
    fn entry(id: u32, flag: u8, rest: u8) -> Entry {
        let mut entry = [rest; 32];
        for (n, value) in [id as f32, 2.5, 0.0, 1.0, 0.75].into_iter().enumerate() {
            entry[n * 4..n * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        entry[20] = flag;
        entry
    }

    fn id(entry: &Entry) -> u32 {
        f32::from_le_bytes(entry[..4].try_into().unwrap()) as u32
    }

    fn thinned(mut entries: Vec<Entry>) -> Vec<Entry> {
        let n = keep_latest(&mut entries);
        entries.truncate(n);
        entries
    }

    #[test]
    fn the_latest_entries_that_differ_are_kept_in_their_order() {
        // A pause: one position in every frame, with whatever lay in the rest of its 32 bytes.
        let pause = thinned((0..986).map(|n| entry(69, 1, n as u8)).collect());
        assert_eq!(pause, [entry(69, 1, 985u32 as u8)]);
        // Three of them in turn.
        let three = thinned((0..900).map(|n| entry(10 + n % 3, 0, 0)).collect());
        assert_eq!(three.iter().map(id).collect::<Vec<_>>(), [10, 11, 12]);
        // All different: the latest 34.
        let many = thinned((0..100).map(|n| entry(n, 0, 0)).collect());
        assert_eq!(many.iter().map(id).collect::<Vec<_>>(), (66..100).collect::<Vec<_>>());
        // The flag is part of an entry, and one that came again counts where it came last.
        let mut mixed: Vec<Entry> = (0..34).map(|_| entry(1, 0, 0)).collect();
        mixed.extend([entry(1, 1, 0), entry(2, 0, 0), entry(1, 0, 0)]);
        assert_eq!(thinned(mixed), [entry(1, 1, 0), entry(2, 0, 0), entry(1, 0, 0)]);
    }

    #[test]
    fn the_stub_fits_and_does_what_the_title_does() {
        let code = stub(0x1122_3344_5566_7788);
        assert_eq!(code.len(), 43, "of the 48 bytes of a slot");
        let (count, compare) = ADD.bytes[COUNT_AND_COMPARE].split_at(6);
        assert_eq!(&code[..6], count);
        assert_eq!(code[6..10], [0x83, 0xF8, 35, 0x72]);
        // The jump over the call lands on the title's comparison, whose flags the title's jne reads after the return.
        let behind = 11 + code[10] as usize;
        assert_eq!(&code[behind..behind + 6], compare);
        assert_eq!(code[behind + 6..], [0xC3]);
        assert_eq!(code[21..29], 0x1122_3344_5566_7788u64.to_le_bytes());
    }

    mod run {
        use super::*;
        use crate::engine::title_code::image::Image;

        /// `add(vehicle, entry, grow, value) -> value`: the title's own code from [`ADD`] on, with what the test needs
        /// round it. `value` goes through rdx, which the title still needs after the entry is stored.
        type Add = extern "system" fn(*mut u8, *const Entry, usize, usize) -> usize;

        /// In place of the title's own growth, by half; the old entries are not freed.
        extern "system" fn grow(vehicle: *mut u8) {
            #[repr(align(32))]
            #[derive(Clone)]
            #[allow(dead_code)]
            struct Aligned(Entry);
            // SAFETY: the test's vehicle.
            unsafe {
                let room = vehicle.add(COUNT - 4).cast::<u32>();
                let count = vehicle.add(COUNT).cast::<u32>().read() as usize;
                let entries = vehicle.add(ENTRIES).cast::<*mut Entry>();
                let more = room.read() + (room.read() / 2).max(1);
                let new = vec![Aligned([0; 32]); more as usize].leak().as_mut_ptr().cast::<Entry>();
                if count != 0 {
                    std::ptr::copy_nonoverlapping(entries.read(), new, count);
                }
                entries.write(new);
                room.write(more);
            }
        }

        fn image() -> (Image, Add) {
            let image = Image::new(&SITES);
            let before = [
                &[0x55u8, 0x57, 0x53][..],                          // push rbp; push rdi; push rbx
                &[0x48, 0x81, 0xEC, 0x00, 0x01, 0x00, 0x00],        // sub rsp, 100h
                &[0x0F, 0x29, 0x74, 0x24, 0x50],                    // movaps [rsp+50h], xmm6
                &[0x0F, 0x29, 0x7C, 0x24, 0x60],                    // movaps [rsp+60h], xmm7
                &[0x48, 0x89, 0xCD],                                // mov rbp, rcx
                &[0x4C, 0x89, 0x44, 0x24, 0x28],                    // mov [rsp+28h], r8
                &[0x4C, 0x89, 0x4C, 0x24, 0x40],                    // mov [rsp+40h], r9
                &[0x0F, 0x10, 0x3A],                                // movups xmm7, [rdx]
                &[0xF3, 0x0F, 0x10, 0x72, 0x10],                    // movss xmm6, [rdx+10h]
                &[0x0F, 0xB6, 0x42, 0x14],                          // movzx eax, byte ptr [rdx+14h]
                &[0x48, 0x89, 0x84, 0x24, 0xC8, 0x00, 0x00, 0x00],  // mov [rsp+0C8h], rax
            ]
            .concat();
            let start = ADD.at - before.len();
            image.write(start, &before);
            let full = ADD.at + ADD.bytes.len();
            let mut growth = [
                &[0x48u8, 0x89, 0xE9][..],             // mov rcx, rbp
                &[0xFF, 0x54, 0x24, 0x28],            // call [rsp+28h]
                &[0x48, 0x8B, 0x54, 0x24, 0x40],      // mov rdx, [rsp+40h]
                &[0x8B, 0x85, 0xCC, 0x04, 0x00, 0x00], // mov eax, [rbp+4CCh]
                &[0xE9],                              // jmp to the store
            ]
            .concat();
            let next = full + growth.len() + 4;
            growth.extend(((STORE.at - next) as u32).to_le_bytes());
            image.write(full, &growth);
            let after = [
                &[0x48u8, 0x89, 0xD0][..],                   // mov rax, rdx
                &[0x0F, 0x28, 0x74, 0x24, 0x50],             // movaps xmm6, [rsp+50h]
                &[0x0F, 0x28, 0x7C, 0x24, 0x60],             // movaps xmm7, [rsp+60h]
                &[0x48, 0x81, 0xC4, 0x00, 0x01, 0x00, 0x00], // add rsp, 100h
                &[0x5B, 0x5F, 0x5D, 0xC3],                   // pop rbx; pop rdi; pop rbp; ret
            ]
            .concat();
            image.write(STORE.at + STORE.bytes.len(), &after);
            // SAFETY: the code just written, for this signature.
            let add = unsafe { std::mem::transmute::<usize, Add>(image.base + start) };
            (image, add)
        }

        struct Vehicle(Vec<u64>);

        impl Vehicle {
            fn new() -> Self {
                Self(vec![0; (ENTRIES + 8) / 8])
            }

            fn at(&mut self) -> *mut u8 {
                self.0.as_mut_ptr().cast()
            }

            fn count(&mut self) -> usize {
                // SAFETY: inside the vehicle.
                unsafe { self.at().add(COUNT).cast::<u32>().read() as usize }
            }

            fn entries(&mut self) -> Vec<Entry> {
                let count = self.count();
                // SAFETY: as many entries as the count says, made by `grow`.
                unsafe { std::slice::from_raw_parts(self.at().add(ENTRIES).cast::<*const Entry>().read(), count) }.to_vec()
            }
        }

        #[test]
        fn the_list_stays_within_the_updates_array() {
            // The title's own instructions need it.
            if !std::arch::is_x86_feature_detected!("avx") {
                return;
            }
            const VALUE: usize = 0xDEAD_BEEF_CAFE_BABE;
            let (image, add) = image();
            let grow = grow as *const () as usize;
            let mut unguarded = Vehicle::new();
            for _ in 0..1_000 {
                assert_eq!(add(unguarded.at(), &entry(69, 1, 0), grow, VALUE), VALUE);
            }
            assert_eq!(unguarded.count(), 1_000, "the title has no limit");

            // SAFETY: the code of the test's own image, which nothing runs now.
            unsafe { place(image.base) }.unwrap();
            // A list that is already too long is cut at the next entry.
            assert_eq!(add(unguarded.at(), &entry(70, 1, 0), grow, VALUE), VALUE);
            assert_eq!(unguarded.entries().iter().map(id).collect::<Vec<_>>(), [69, 70]);

            let mut vehicle = Vehicle::new();
            for n in 0..1_000 {
                assert_eq!(add(vehicle.at(), &entry(69, 1, 0), grow, VALUE), VALUE, "rdx, entry {n}");
                assert!((1..=MOST).contains(&vehicle.count()), "entry {n}");
            }
            for n in 0..200 {
                assert_eq!(add(vehicle.at(), &entry(n, n as u8 & 1, 0), grow, VALUE), VALUE);
                assert!(vehicle.count() <= MOST);
            }
            let entries = vehicle.entries();
            assert_eq!(entries.len(), MOST);
            for (n, got) in (165..).zip(&entries) {
                assert_eq!(got[..WRITTEN], entry(n, n as u8 & 1, 0)[..WRITTEN], "entry {n}");
            }
        }

        #[test]
        fn other_code_is_left_as_it_is() {
            Image::new(&SITES).refuses_other_code(&SITES, place);
        }
    }
}
