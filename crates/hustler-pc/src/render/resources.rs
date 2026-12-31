// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The engine's resource objects (`docs/PC_RENDER.md`, "The device").
//!
//! The engine has its device make an object for each buffer and texture. With its graphics functions replaced it asks such an object for next to
//! nothing: where its memory is, and what it asked for itself. So an object of ours is what it was asked for and an address in the title's memory;
//! what the card has in its place is found by either of the two (`buffers.rs`, `textures.rs`, `files.rs`).
//!
//! Views and lists name objects by their addresses, and may do so when the object is gone. So the memory of one that is gone is not given back
//! but used again, as late as can be: until then it says that nothing is there. The engine keeps its records of views for longer than that,
//! as copies in tables it has ready. So a record names an object by its address and its turn there ([`Name`]): what comes after it in the same
//! place is another.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::Ordering::{AcqRel, Relaxed};
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicUsize};
use std::sync::{Arc, Mutex, PoisonError};

use super::objects::{DONE, Head, Method, RESOURCE, Table, none, object, one_of};
use super::sizes;

/// Flags of a texture the card writes: a target, depth, or one for shaders to write.
const DRAWN: u32 = 7;
const BUFFER: u32 = 1;

/// What an object of the engine's is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum What {
    Buffer { address: u64, bytes: u64 },
    /// `desc`: `D3D12_RESOURCE_DESC` as words, the engine's own (console formats, flags and all). `address`: where its memory begins, or the name
    /// the loader has for a texture of the game's files (`super::files::is_handle`).
    Texture { desc: [u32; 14], address: u64 },
}

/// Who hears what the engine does with its textures. `object`: the object's address.
pub(crate) trait Hears: Send + Sync {
    /// There is a texture at `address`; `drawn`: one the card writes.
    fn made(&self, object: usize, address: u64, drawn: bool);
    /// The processor has written what it wanted into one that the card does not write.
    fn written(&self, object: usize, address: u64);
    /// It goes: its memory is there until this returns.
    fn gone(&self, object: usize, address: u64, drawn: bool);
}

/// The title's functions for memory of the graphics': bytes and what kind; what was given and its kind.
pub(super) use crate::system::{Allocate as Take, Free as Give};

/// Memory of an object's own.
pub(super) struct Block {
    at: u64,
    kind: u64,
    give: Give,
}

impl Block {
    /// Memory of `size`, all noughts, for a heap of type `heap`, from the title's own allocator: the engine has it put its screen's pictures into a
    /// block it keeps for them, and checks that they fill it.
    pub(super) fn take((take, give): (Take, Give), size: sizes::Size, heap: u32) -> Option<Block> {
        /// The allocator's number for the graphics', and its kinds of memory: for the card, and for the processor.
        const GRAPHICS: u64 = 128 << 16;
        const FOR_THE_CARD: u64 = 1 << 29;
        const FOR_BOTH: u64 = 3 << 29;
        let pages: u64 = if size.bytes >= 2 << 20 { 2 } else { 1 };
        let kind = GRAPHICS | pages << 14 | u64::from(size.step.trailing_zeros()) << 24 | if heap == 1 { FOR_THE_CARD } else { FOR_BOTH };
        let at = take(size.bytes as usize, kind);
        if at.is_null() {
            return None;
        }
        // SAFETY: the allocator gave that many bytes.
        unsafe { at.cast::<u8>().write_bytes(0, size.bytes as usize) };
        Some(Block { at: at as u64, kind, give })
    }

    pub(super) fn address(&self) -> u64 {
        self.at
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        (self.give)(self.at as *mut c_void, self.kind);
    }
}

/// What an object is made of.
pub(super) struct Of {
    /// Its description, its heap's (`D3D12_HEAP_PROPERTIES`) and that one's flags.
    pub(super) desc: [u32; 14],
    pub(super) heap: [u32; 5],
    pub(super) flags: u32,
    /// Where it lies, or its name.
    pub(super) address: u64,
    /// Its own, which goes back with it.
    pub(super) _memory: Option<Block>,
}

#[repr(C)]
struct Resource {
    head: Head,
    of: Of,
    /// Locks of the processor's that are open.
    open: AtomicU32,
    /// Which one it is of those that have had this place. (Not 0: that is nobody.)
    turn: AtomicU16,
    hears: Option<Arc<dyn Hears>>,
}

static RESOURCES: Table<30> = Table({
    let mut f = object::<Resource, 30>(none!(RESOURCE: 0 1 2));
    f[2] = let_go as Method;
    f[8] = opened as Method; // 0x40
    f[9] = closed as Method; // 0x48
    f[10] = description as Method; // 0x50
    f[11] = address as Method; // 0x58
    f[14] = heap as Method; // 0x70
    f
});

impl Resource {
    fn what(&self) -> What {
        let desc = &self.of.desc;
        match desc[0] {
            BUFFER => What::Buffer { address: self.of.address, bytes: u64::from(desc[4]) | u64::from(desc[5]) << 32 },
            _ => What::Texture { desc: *desc, address: self.of.address },
        }
    }

    /// One with memory that the processor can write into, which the card does not write.
    fn filled(&self) -> bool {
        self.of.desc[0] != BUFFER && self.of.desc[12] & DRAWN == 0 && !super::files::is_handle(self.of.address)
    }

    fn tell(&self, f: impl FnOnce(&dyn Hears, usize)) {
        if let Some(hears) = &self.hears {
            f(&**hears, std::ptr::from_ref(self) as usize);
        }
    }
}

/// Places of objects: those free, the one free longest first, and how many there are in all.
static PLACES: Mutex<(VecDeque<usize>, usize)> = Mutex::new((VecDeque::new(), 0));
/// Objects there are.
static THERE: AtomicUsize = AtomicUsize::new(0);
/// So many places are made at a time, and as many rest before the first of them is used again.
const AT_ONCE: usize = 1024;

/// An object for the engine, which has it from here on. `hears` is told of it if it is a texture.
pub(super) fn make(of: Of, hears: Option<&Arc<dyn Hears>>) -> usize {
    let texture = of.desc[0] != BUFFER;
    let (address, drawn) = (of.address, of.desc[12] & DRAWN != 0);
    let place = {
        let mut p = PLACES.lock().unwrap_or_else(PoisonError::into_inner);
        let (free, all) = &mut *p;
        if free.len() < AT_ONCE {
            let more: Box<[std::mem::MaybeUninit<Resource>]> = Box::new_zeroed_slice(AT_ONCE);
            // (For good: see the module.)
            free.extend(Box::leak(more).iter().map(|r| r.as_ptr() as usize));
            *all += AT_ONCE;
        }
        free.pop_front().expect("there are more than one")
    };
    THERE.fetch_add(1, Relaxed);
    let hears = hears.filter(|_| texture).cloned();
    // SAFETY: a place for one that nobody uses; it was all noughts at first, and the count stays when its object goes.
    unsafe {
        let place = place as *mut Resource;
        let before = (*(&raw const (*place).turn)).load(Relaxed);
        let turn = AtomicU16::new(before.checked_add(1).unwrap_or(1));
        place.write(Resource { head: Head::new(&RESOURCES), of, open: AtomicU32::new(0), turn, hears: hears.clone() });
    }
    if let Some(hears) = hears {
        hears.made(place, address, drawn);
    }
    place
}

#[inline]
fn at<'a>(api: usize) -> Option<&'a Resource> {
    // SAFETY: the engine names objects of ours; the places of those that are gone say so.
    unsafe { one_of::<Resource, 30>(api, &RESOURCES) }
}

/// What the object at `api` is; `None`: there is none (any more).
#[inline]
pub(crate) fn what(api: usize) -> Option<What> {
    at(api).map(Resource::what)
}

/// Whether the object at `api` was created with its own dedicated memory (`with_memory`),
/// as opposed to placed at a caller-supplied address (`at_address`, e.g. alias pool or file handle).
#[inline]
pub(crate) fn own_memory(api: usize) -> bool {
    api >= 0x1_0000 && at(api).is_some_and(|r| r.of._memory.is_some())
}

/// An object as a record names it: see the module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Name {
    pub(crate) object: usize,
    /// 0: there was none when the record was written.
    pub(crate) turn: u16,
}

impl Name {
    /// The name of the object that is at `api` now.
    #[inline]
    pub(crate) fn of(api: usize) -> Name {
        Name { object: api, turn: at(api).map_or(0, |r| r.turn.load(Relaxed)) }
    }

    /// What it names; `None`: that is gone, whoever has its place now.
    #[inline]
    pub(crate) fn what(self) -> Option<What> {
        at(self.object).filter(|r| r.turn.load(Relaxed) == self.turn).map(Resource::what)
    }
}

pub(super) fn line() -> String {
    let all = PLACES.lock().unwrap_or_else(PoisonError::into_inner).1;
    format!("the engine has {} objects of memory in {all} places", THERE.load(Relaxed))
}

extern "system" fn let_go(this: *const Resource) -> u32 {
    // SAFETY: an object of ours that the engine has.
    let of = unsafe { &*this };
    let left = of.head.references.fetch_sub(1, AcqRel) - 1;
    if left == 0 {
        if of.of.desc[0] != BUFFER {
            if of.of._memory.is_none() && of.of.address != 0 {
                super::poolheap::gone(this as usize, of.of.address as usize);
            }
            of.tell(|h, object| h.gone(object, of.of.address, of.of.desc[12] & DRAWN != 0));
        }
        // SAFETY: nobody else has it; its place says from now on that nothing is there.
        unsafe {
            std::ptr::drop_in_place(this.cast_mut());
            this.cast_mut().cast::<usize>().write(0);
        }
        THERE.fetch_sub(1, Relaxed);
        PLACES.lock().unwrap_or_else(PoisonError::into_inner).0.push_back(this as usize);
    }
    left
}

/// The processor is to read or write it. (All of it is always there.)
extern "system" fn opened(this: &Resource, _part: u32, _reads: usize, out: *mut u64) -> i32 {
    if this.filled() {
        this.open.fetch_add(1, Relaxed);
    }
    if !out.is_null() {
        // SAFETY: the engine's place for the address.
        unsafe { out.write(this.of.address) };
    }
    DONE
}

/// It has. (Which parts it wrote is not said for textures; when several levels were open, the last one to be closed counts.)
extern "system" fn closed(this: &Resource, _part: u32, _wrote: usize) {
    if this.filled() && this.open.fetch_update(AcqRel, Relaxed, |n| Some(n.saturating_sub(1))).is_ok_and(|n| n <= 1) {
        this.tell(|h, object| h.written(object, this.of.address));
    }
}

extern "system" fn description(this: &Resource, out: *mut [u32; 14]) {
    if !out.is_null() {
        // SAFETY: the engine's place for it.
        unsafe { out.write_unaligned(this.of.desc) };
    }
}

extern "system" fn address(this: &Resource) -> u64 {
    this.of.address
}

extern "system" fn heap(this: &Resource, properties: *mut [u32; 5], flags: *mut u32) -> i32 {
    // SAFETY: the engine's places for them, or none.
    unsafe {
        if !properties.is_null() {
            properties.write_unaligned(this.of.heap);
        }
        if !flags.is_null() {
            flags.write_unaligned(this.of.flags);
        }
    }
    DONE
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::objects::tests::call;
    use super::*;
    use std::sync::atomic::AtomicU64;

    /// An object that nobody hears of.
    pub(in super::super) fn plain(desc: [u32; 14], address: u64) -> usize {
        make(Of { desc, heap: [1, 0, 0, 1, 1], flags: 0, address, _memory: None }, None)
    }

    pub(in super::super) fn buffer(address: u64, bytes: u64) -> usize {
        plain([1, 0, 0, 0, bytes as u32, (bytes >> 32) as u32, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0], address)
    }

    /// What was said, and whether the object has the memory of [`take`].
    #[derive(Default)]
    struct Heard(Mutex<Vec<String>>, bool);

    impl Hears for Heard {
        fn made(&self, object: usize, address: u64, drawn: bool) {
            assert!(what(object).is_some());
            self.0.lock().unwrap().push(format!("made {address:#x} {drawn}"));
        }
        fn written(&self, _: usize, address: u64) {
            self.0.lock().unwrap().push(format!("written {address:#x}"));
        }
        fn gone(&self, object: usize, address: u64, drawn: bool) {
            // (Its memory is still there.)
            assert!(what(object).is_some() && (!self.1 || GIVEN.load(Relaxed) == 0));
            self.0.lock().unwrap().push(format!("gone {address:#x} {drawn}"));
        }
    }

    const TEXTURE: [u32; 14] = [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 28, 1, 0, 0, 0, 0];

    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static GIVEN: AtomicU64 = AtomicU64::new(0);

    extern "system" fn take(bytes: usize, kind: u64) -> *mut c_void {
        assert_eq!((bytes, kind), (16 << 10, 128 << 16 | 1 << 14 | 12 << 24 | 1 << 29));
        let at = Box::leak(vec![7u64; bytes / 8].into_boxed_slice()).as_mut_ptr();
        MEMORY.store(at as u64, Relaxed);
        at.cast()
    }
    extern "system" fn give(at: *mut c_void, kind: u64) {
        assert_eq!((at as u64, kind >> 29), (MEMORY.load(Relaxed), 1));
        GIVEN.fetch_add(1, Relaxed);
    }

    #[test]
    fn an_object_says_what_it_was_made_of_until_it_is_gone() {
        let heard = Arc::new(Heard(Mutex::default(), true));
        let hears: Arc<dyn Hears> = heard.clone();
        let said = || std::mem::take(&mut *heard.0.lock().unwrap());
        let size = sizes::of(&TEXTURE).unwrap();
        let memory = Block::take((take, give), size, 1).unwrap();
        let address = memory.at;
        // SAFETY: the memory just taken.
        assert!(unsafe { std::slice::from_raw_parts(address as *const u8, size.bytes as usize) }.iter().all(|&b| b == 0));
        let o = make(Of { desc: TEXTURE, heap: [1, 0, 0, 1, 1], flags: 8, address, _memory: Some(memory) }, Some(&hears));
        assert_eq!((what(o), said()), (Some(What::Texture { desc: TEXTURE, address }), vec![format!("made {address:#x} false")]));
        let (mut desc, mut properties, mut flags, mut at) = ([0u32; 14], [0u32; 5], 0u32, 0u64);
        call!(o, 0x50, &raw mut desc => *mut [u32; 14]);
        assert_eq!(call!(o, 0x70, &raw mut properties => *mut [u32; 5], &raw mut flags => *mut u32) as i32, DONE);
        assert_eq!((desc, properties, flags, call!(o, 0x58)), (TEXTURE, [1, 0, 0, 1, 1], 8, address));
        // The processor writes two levels at a time: one word for both. One lock nobody opened is over, too.
        for _ in 0..2 {
            assert_eq!(call!(o, 0x40, 0 => u32, 0 => usize, &raw mut at => *mut u64) as i32, DONE);
        }
        call!(o, 0x48, 0 => u32, 0 => usize);
        assert_eq!((at, said().len()), (address, 0));
        call!(o, 0x48, 0 => u32, 0 => usize);
        call!(o, 0x48, 0 => u32, 0 => usize);
        assert_eq!(said(), vec![format!("written {address:#x}"); 2]);
        // The last one to let go of it.
        assert_eq!((call!(o, 0x8), call!(o, 0x10), what(o).is_some(), GIVEN.load(Relaxed)), (2, 1, true, 0));
        assert_eq!((call!(o, 0x10), what(o), GIVEN.load(Relaxed)), (0, None, 1));
        assert_eq!(said(), [format!("gone {address:#x} false")]);
        // Its place is used again after all the others.
        let others: Vec<usize> = (0..AT_ONCE - 1).map(|n| buffer(n as u64, 16)).collect();
        assert!(!others.contains(&o));
        assert_eq!(what(others[5]), Some(What::Buffer { address: 5, bytes: 16 }));
        assert!(what(0).is_none() && Name::default().what().is_none());
    }

    /// Makes objects until one has the place of `gone`, as buffers of `bytes` at `address`.
    pub(in super::super) fn another_at(gone: usize, address: u64, bytes: u64) {
        assert!(what(gone).is_none());
        // (Other tests make some meanwhile, but none of them for good, nor so many.)
        assert!((0..1 << 20).any(|_| buffer(address, bytes) == gone), "the place is never used again");
    }

    #[test]
    fn a_name_is_not_that_of_the_next_in_its_place() {
        let o = plain(TEXTURE, 0x7000);
        let name = Name::of(o);
        assert_eq!((name.object, name.what()), (o, Some(What::Texture { desc: TEXTURE, address: 0x7000 })));
        assert_eq!(call!(o, 0x10), 0);
        assert_eq!((name.what(), Name::of(o).turn), (None, 0));
        another_at(o, 0x9000, 64);
        assert_eq!((what(o), name.what()), (Some(What::Buffer { address: 0x9000, bytes: 64 }), None));
        assert_eq!(Name::of(o).what(), what(o));
        assert_ne!(Name::of(o), name);
    }

    #[test]
    fn nothing_is_said_of_what_the_card_writes_and_of_names() {
        let heard = Arc::new(Heard::default());
        let hears: Arc<dyn Hears> = heard.clone();
        let mut target = TEXTURE;
        target[12] = 5;
        let name = super::super::files::tests::NAME;
        let all = [(target, 0x1000u64), (TEXTURE, name), ([1, 0, 0, 0, 64, 0, 1, 1, 0, 1, 0, 1, 0, 0], 0x3000)];
        for (desc, address) in all {
            let o = make(Of { desc, heap: [1; 5], flags: 0, address, _memory: None }, Some(&hears));
            let mut at = 0;
            call!(o, 0x40, 0 => u32, 0 => usize, &raw mut at => *mut u64);
            call!(o, 0x48, 0 => u32, 0 => usize);
            assert_eq!((at, call!(o, 0x58)), (address, address));
            call!(o, 0x10);
        }
        assert_eq!(*heard.0.lock().unwrap(), ["made 0x1000 true".to_owned(), "gone 0x1000 true".into(), format!("made {name:#x} false"), format!("gone {name:#x} false")]);
    }
}
