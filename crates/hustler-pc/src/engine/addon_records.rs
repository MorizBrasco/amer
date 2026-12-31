// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Add-on cars' wheel and lamp records, taken out of the title's stores with the document they came with.
//!
//! What a loaded document says of a car's wheels and lamps are records: the document adds each to a store under its
//! model's name (`sub_1432D3A00`, `sub_1432D3670`) and takes it out when it is let go (`sub_1432D3B00`,
//! `sub_1432D3770`). To take one out the title looks for the name alone, and the first entry it comes to is the one
//! that goes. For its own cars that is right: each is in one document. A car made with Vehicle Workshop is in two,
//! its own document and the list of all of them, under one name. When its own document is let go, the entry that goes
//! can be the list's, and the one that stays points at memory that by then holds something else: the next car of that
//! model reads its wheels there and the game ends (a crash in `sub_140FD0890`, 2026-12-22, a car taken out for the
//! second time).
//!
//! The title's functions stay as they are. Before one runs, the store is looked at as it will be: where the title
//! would come to the entry of another document, that one and the right one change places. Both have the same name,
//! so the store stays in its order and the title takes out the right one. A record without an entry of its own takes
//! none out.
//!
//! `LARP_PC_GAME_GUARDS=0` leaves the title alone.
//!
//! Taken from Suspect Native 3.1.1 (github.com/DKSus17/Suspect, GPL-3.0-or-later).
//! From Suspect Classic (`apps/suspect/src/addon_records.rs`), where the title is the game, on 2026-12-28.

use std::cmp::Ordering as Compared;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::engine::title_code::{self, Site};

/// `push r14; push rsi; push rdi; push rbx; sub rsp, 28h`: what the detours take from each function.
const ENTRY: usize = 9;
/// The functions that take a record out, wheels and lamps: that entry, and the `mov rsi, [rip+disp32]` that reads the pointer to their store.
const REMOVE: [Site; 2] = [
    Site { at: 0x32D_3B00, bytes: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x35, 0xC0, 0xFA, 0x11, 0x06] },
    Site { at: 0x32D_3770, bytes: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x35, 0x68, 0xFA, 0x78, 0x06] },
];
/// Where the pointers to the two stores are.
const STORE: [usize; 2] = [0x93F_35D0, 0x9A6_31E8];
/// Where the address is that the stores' 32-bit entries count from.
const HEAP_AT: usize = 0xAB8_3EC0;

/// Where the pointer to each store is, the title's functions, and where the pointer to its heap is.
static STORES: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static ORIGINALS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static HEAP: AtomicUsize = AtomicUsize::new(0);

/// How often an entry of another document would have gone.
static PUT_RIGHT: AtomicU64 = AtomicU64::new(0);

/// What there is to do before the title takes a record out.
#[derive(Debug, PartialEq, Eq)]
enum Before {
    /// It finds the right one, or none.
    Nothing,
    /// These two entries change places.
    Swap(usize, usize),
    /// It would take out another document's, and the record has none.
    Leave,
}

/// Looks at a store of `count` entries as the title will, for the record named `name`: `name_at` is an entry's name
/// and `own` says whether it is the record's own.
fn before(count: usize, in_order: bool, name: u64, name_at: impl Fn(usize) -> u64, own: impl Fn(usize) -> bool) -> Before {
    let found = if in_order { search(count, name, &name_at) } else { (0..count).find(|&i| name_at(i) == name) };
    match found {
        None => Before::Nothing,
        Some(found) if own(found) => Before::Nothing,
        Some(found) => (0..count).find(|&i| own(i) && name_at(i) == name).map_or(Before::Leave, |right| Before::Swap(found, right)),
    }
}

/// The title's own search of a store in order: of several entries with one name it matters which it ends on.
fn search(count: usize, name: u64, name_at: impl Fn(usize) -> u64) -> Option<usize> {
    let (mut low, mut high) = (0, count.checked_sub(1)?);
    loop {
        let middle = (low + high) / 2;
        match name_at(middle).cmp(&name) {
            Compared::Equal => return Some(middle),
            Compared::Greater => high = middle.checked_sub(1)?,
            Compared::Less => low = middle + 1,
        }
        if low > high {
            return None;
        }
    }
}

/// Makes the entry the title comes to for `record` its own. `false`: the title's function is not to run.
///
/// # Safety
/// `store_at` holds null or the address of a store of the title's, `heap_at` the address its entries count from, and
/// `record` is one of its records or null, as the title's function takes it: no other thread changes the store
/// meanwhile, which that function relies on as well.
unsafe fn put_right(store_at: usize, heap_at: usize, record: usize) -> bool {
    // SAFETY: by contract. A record: its name at +8. A store: +0x14 how many entries, +0x18 their list (32 bits each,
    // counted from the heap), +0x20 it is kept in order, +0x21 it is not in order since something changed. An entry:
    // +0x10 its record, +0x20 its name.
    unsafe {
        let pointer = |at: usize| (at as *const usize).read_unaligned();
        let byte = |at: usize| (at as *const u8).read();
        let store = pointer(store_at);
        if store == 0 || record == 0 {
            return true;
        }
        let name = pointer(record + 8) as u64;
        let (count, list) = (((store + 0x14) as *const u32).read_unaligned() as usize, pointer(store + 0x18));
        if name == 0 || count == 0 || list == 0 {
            return true;
        }
        let entries = std::slice::from_raw_parts_mut(list as *mut u32, count);
        let heap = pointer(heap_at);
        let at = |i: usize| (entries[i] != 0).then(|| heap + entries[i] as usize);
        let in_order = byte(store + 0x20) == 1 && byte(store + 0x21) != 1;
        let plan = before(count, in_order, name, |i| at(i).map_or(0, |entry| pointer(entry + 0x20) as u64), |i| at(i).is_some_and(|entry| pointer(entry + 0x10) == record));
        match plan {
            Before::Nothing => return true,
            Before::Swap(found, right) => entries.swap(found, right),
            Before::Leave => {}
        }
        if PUT_RIGHT.fetch_add(1, Ordering::Relaxed) < 4 {
            tracing::info!("add-on cars: the title was about to take out another document's record of car {name:#018x} ({plan:?} of {count}); put right");
        }
        plan != Before::Leave
    }
}

/// The title's function for records of `kind`, once its store is right.
///
/// # Safety
/// Called as the title calls its function.
unsafe fn removed(kind: usize, record: usize) -> usize {
    // SAFETY: the hook is placed after these are set; the title gives a record of its own.
    unsafe {
        if !put_right(STORES[kind].load(Ordering::Relaxed), HEAP.load(Ordering::Relaxed), record) {
            return 0;
        }
        let original: unsafe extern "system" fn(usize) -> usize = std::mem::transmute(ORIGINALS[kind].load(Ordering::Acquire));
        original(record)
    }
}

unsafe extern "system" fn wheel_removed(record: usize) -> usize {
    // SAFETY: the title's call.
    unsafe { removed(0, record) }
}

unsafe extern "system" fn lamp_removed(record: usize) -> usize {
    // SAFETY: the title's call.
    unsafe { removed(1, record) }
}

/// # Safety
/// `base` is the mapped program of the build, of which nothing runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe { title_code::compare(base, &[&REMOVE[0], &REMOVE[1]]) }?;
    HEAP.store(base + HEAP_AT, Ordering::Relaxed);
    for (kind, hook) in [wheel_removed as *const () as usize, lamp_removed as *const () as usize].into_iter().enumerate() {
        STORES[kind].store(base + STORE[kind], Ordering::Relaxed);
        // SAFETY: as above; whole instructions without a relative operand, and the hook has the function's signature.
        unsafe { larp_loader::detour(base + REMOVE[kind].at, &REMOVE[kind].bytes[..ENTRY], &[], hook, &ORIGINALS[kind]) }.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Call before the game runs.
pub(super) fn install(base: usize) {
    // SAFETY: the mapped program of the build, before any thread of the game runs.
    title_code::guard(title_code::GUARDS, "add-on cars' wheels and lamps", "taking such a car out twice can end the game", || unsafe { place(base) });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store as the title has it, on a heap of its own: entries with a name and their record.
    struct Fake {
        heap: Vec<u64>,
        list: Vec<u32>,
        store: Vec<u64>,
        at: [usize; 2],
    }

    /// Record `i` is at `RECORD * i` in its own block, its name at +8.
    const WORDS: usize = 6;

    impl Fake {
        fn new(entries: &[(u64, usize)], in_order: bool) -> Fake {
            let mut heap = vec![0u64; WORDS * (entries.len() + 1)];
            let mut list = Vec::new();
            for (i, &(name, record)) in entries.iter().enumerate() {
                let at = WORDS * (i + 1);
                (heap[at + 2], heap[at + 4]) = (record as u64, name);
                list.push((at * 8) as u32);
            }
            let mut store = vec![0u64; 5];
            store[2] = (entries.len() as u64) << 32;
            store[3] = list.as_ptr() as u64;
            store[4] = if in_order { 0x0001 } else { 0x0101 };
            let at = [store.as_ptr() as usize, heap.as_ptr() as usize];
            Fake { heap, list, store, at }
        }

        fn put_right(&self, record: &[u64; 2]) -> bool {
            let [store, heap] = &self.at;
            // SAFETY: the store above, for one thread.
            unsafe { put_right(std::ptr::from_ref(store) as usize, std::ptr::from_ref(heap) as usize, record.as_ptr() as usize) }
        }

        /// What the title does then: the entry it finds by the name goes.
        fn title_removes(&mut self, name: u64) -> Option<usize> {
            let count = (self.store[2] >> 32) as usize;
            let name_at = |i: usize| self.heap[self.list[i] as usize / 8 + 4];
            let found = if self.store[4] == 1 { search(count, name, name_at) } else { (0..count).find(|&i| name_at(i) == name) }?;
            let record = self.heap[self.list[found] as usize / 8 + 2] as usize;
            self.list.remove(found);
            self.store[2] = ((count - 1) as u64) << 32;
            Some(record)
        }

        fn names(&self) -> Vec<u64> {
            self.list.iter().map(|at| self.heap[*at as usize / 8 + 4]).collect()
        }
    }

    /// A car in two documents: whichever is let go first takes its own entry out, in a store in order and in one that
    /// is not, wherever the two are and whatever else is there.
    #[test]
    fn the_right_one_of_two_entries_with_one_name_goes() {
        let records: Vec<[u64; 2]> = [10, 20, 20, 30, 40, 50, 50, 60].map(|name| [0, name]).to_vec();
        let address = |i: usize| records[i].as_ptr() as usize;
        for in_order in [true, false] {
            for own in 0..records.len() {
                let name = records[own][1];
                let entries: Vec<(u64, usize)> = (0..records.len()).map(|i| (records[i][1], address(i))).collect();
                let mut fake = Fake::new(&entries, in_order);
                assert!(fake.put_right(&records[own]));
                assert_eq!(fake.names(), [10, 20, 20, 30, 40, 50, 50, 60], "in the same order");
                assert_eq!(fake.title_removes(name), Some(address(own)), "{own}, in order: {in_order}");
                // The other document's goes with its own.
                if let Some(other) = (0..records.len()).find(|&i| i != own && records[i][1] == name) {
                    assert!(fake.put_right(&records[other]));
                    assert_eq!(fake.title_removes(name), Some(address(other)));
                }
                assert!(!fake.names().contains(&name));
            }
        }
    }

    #[test]
    fn a_record_without_an_entry_takes_none_out() {
        let (known, stranger, unnamed) = ([0u64, 20], [0u64, 20], [0u64, 0]);
        let fake = Fake::new(&[(10, 1), (20, known.as_ptr() as usize), (30, 3)], true);
        assert!(!fake.put_right(&stranger), "the other's stays");
        assert!(fake.put_right(&known) && fake.put_right(&unnamed));
        assert!(fake.put_right(&[0, 25]), "the title finds nothing by itself");
        let empty = Fake::new(&[], true);
        assert!(empty.put_right(&known));
        let nothing = 0usize;
        // SAFETY: a store that is not there yet.
        assert!(unsafe { put_right(std::ptr::from_ref(&nothing) as usize, 0, known.as_ptr() as usize) });
    }

    /// Every place of a store in order is found as the title finds it, and what is not there ends the search.
    #[test]
    fn the_search_ends() {
        for count in 0..40usize {
            let name_at = |i: usize| (i as u64 + 1) * 10;
            for i in 0..count {
                assert_eq!(search(count, name_at(i), name_at), Some(i));
            }
            for name in [0, 5, 15, 1000] {
                assert_eq!(search(count, name, name_at), None, "{name} in {count}");
            }
        }
    }

    #[test]
    fn the_stores_are_those_the_functions_read() {
        for (site, store) in REMOVE.iter().zip(STORE) {
            assert_eq!(site.bytes[ENTRY..ENTRY + 3], [0x48, 0x8B, 0x35]);
            let distance = i32::from_le_bytes(site.bytes[ENTRY + 3..].try_into().unwrap());
            assert_eq!((site.at + site.bytes.len()).wrapping_add_signed(distance as isize), store);
        }
    }

    #[test]
    fn other_code_is_left_as_it_is() {
        let sites = [&REMOVE[0], &REMOVE[1]];
        crate::engine::title_code::image::Image::new(&sites).refuses_other_code(&sites, place);
    }
}
