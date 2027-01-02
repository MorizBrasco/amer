// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the engine, the storage queue and the slots see of the files' textures, with the card's own bytes read back.

use std::sync::atomic::AtomicBool;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::super::files_tiles::tests::{described, painted};
use super::super::testgpu::Gpu;
use super::*;

/// A name the books give a texture.
pub(in super::super) const NAME: u64 = HANDLE | 5;

/// What slots were told: which, in which turn, the first level and number of levels it shows (`None`: nothing), and whether more is coming.
type Said = (u32, u32, Option<(u32, u32)>, bool);

#[derive(Default)]
struct Slots {
    turns: Mutex<HashMap<u32, u32>>,
    said: Mutex<Vec<Said>>,
    left: Mutex<Vec<(u32, u32)>>,
    awaited: Mutex<Vec<(u32, u32)>>,
}

impl Shows for Slots {
    fn there(&self, slot: u32, turn: u32) -> bool {
        lock(&self.turns).get(&slot).is_none_or(|t| *t == turn)
    }
    fn arrived(&self, slot: u32, turn: u32, now: &dyn Fn() -> Seen) {
        let (what, coming) = match now() {
            Seen::Here { what, coming } => (what, coming),
            Seen::Coming => (None, true),
            Seen::Nothing => (None, false),
        };
        lock(&self.said).push((slot, turn, what.map(|t| (t.words[4], t.words[5])), coming));
    }
    fn left(&self, slot: u32, turn: u32) {
        lock(&self.left).push((slot, turn));
    }
    fn awaited(&self, slot: u32, turn: u32, now: &dyn Fn() -> bool) {
        if now() {
            lock(&self.awaited).push((slot, turn));
        }
    }
}

/// A texture of the files as the engine knows it, and what is really in it.
struct File {
    key: Key,
    layout: Layout,
    tiled: Vec<u8>,
    pieces: BTreeMap<(u32, u32), Vec<u8>>,
}

impl File {
    fn new(key: Key, seed: u32) -> File {
        let layout = tiles::layout(&key).expect("a layout");
        let (tiled, pieces) = painted(&layout, seed);
        File { key, layout, tiled, pieces }
    }
    fn range(&self, kind: Kind, first: u32, content: Option<u32>) -> Range {
        Range {
            kind,
            desc: self.key,
            first,
            cpu_read: false,
            shifted: false,
            content: content.map(|index| Content { path: 7, index }),
        }
    }
    /// The bytes of the levels from `first` up to `end` of a slice: from, to.
    fn levels(&self, first: u32, end: u32, slice: u32) -> (u64, u64) {
        (tiles::place(&self.layout, end - 1, slice).0, tiles::place(&self.layout, first, slice).1)
    }
}

struct Bench {
    gpu: Gpu,
    port: Arc<Files>,
    slots: Arc<Slots>,
}

impl Bench {
    fn new() -> Option<Bench> {
        let gpu = Gpu::get()?;
        let port = Files::new(&gpu.device).expect("the books");
        let slots = Arc::new(Slots::default());
        let weak: Weak<Slots> = Arc::downgrade(&slots);
        port.shown_by(weak);
        Some(Bench { gpu, port, slots })
    }

    /// The storage queue's part of a read: the bytes from `offset` on come in pieces, the last ones first, and one of them twice.
    fn read(&self, handle: u64, offset: u64, bytes: &[u8], ok: bool) {
        let at = self.port.read_into(handle, offset, bytes.len() as u64) as usize;
        self.land(at, bytes, ok);
    }

    fn land(&self, at: usize, bytes: &[u8], ok: bool) {
        let step = (bytes.len() / 5).max(1);
        let mut cuts: Vec<(usize, usize)> = (0..bytes.len()).step_by(step).map(|a| (a, (a + step).min(bytes.len()))).collect();
        cuts.reverse();
        let (from, to) = cuts[0];
        cuts.insert(1, (from.saturating_sub(step / 2), to));
        for (n, (from, to)) in cuts.into_iter().enumerate() {
            let Landing::Texture(memory, begins) = self.port.landing(at + from, to - from) else { panic!("the bytes at {from} have no place") };
            assert_eq!(begins, from);
            // SAFETY: memory of the read, whose request this is.
            unsafe { std::ptr::copy_nonoverlapping(bytes[from..].as_ptr(), (at + from) as *mut u8, to - from) };
            self.port.bytes_landed(&memory, begins, to - from, ok || n != 2);
        }
    }

    fn texture(&self, handle: u64) -> Option<Arc<Tex>> {
        self.port.books().get(handle)?.shown.clone()
    }

    /// The handle shows the file's levels from `first` on, every byte of them.
    fn holds(&self, handle: u64, file: &File, first: u32) {
        let tex = self.texture(handle).expect("a texture");
        assert_eq!(tex.held, first);
        for level in first..file.layout.desc.mips {
            let want: Vec<u8> = (0..tiles::slices(&file.layout)).flat_map(|s| file.pieces[&(level, s)].clone()).collect();
            assert!(self.port.card.read(&tex, &file.layout, level).expect("read back") == want, "level {level}");
        }
    }

    /// What slots were told since the last time, by slot.
    fn said(&self) -> Vec<Said> {
        let mut said = std::mem::take(&mut *lock(&self.slots.said));
        said.sort_unstable();
        said
    }

    fn quiet(&self) {
        assert_eq!(self.gpu.complaints(), Vec::<String>::new());
    }
}

/// The words of a view of all levels from `first` on.
fn view_from(first: u32) -> [u32; 10] {
    [0, 4, 0x1688, 0, first, u32::MAX, 0, 0, 0, 0]
}

#[test]
fn a_texture_is_shown_when_its_last_byte_is_there() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 512, 256, 1, 10, 98), 1);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::Whole, 2, None));
    assert!(is_handle(handle) && p.wants_reads(handle) && !p.reads_pending(handle));
    // Its view is written before anything is there.
    assert!(matches!(f.view(handle, 40, 3, Some(&view_from(2))), Seen::Nothing));
    let bytes = &file.tiled[..file.layout.bytes_from(2) as usize];
    let at = p.read_into(handle, 0, bytes.len() as u64) as usize;
    p.issued(handle);
    assert!(p.reads_pending(handle));
    // Requests elsewhere are none of ours, and one past the end goes nowhere.
    assert!(matches!(p.landing(at - 4096, 16), Landing::There) && matches!(p.landing(at + bytes.len() - 8, 16), Landing::Across));
    b.land(at, bytes, true);
    assert!(!p.reads_pending(handle) && matches!(p.landing(at, 16), Landing::There));
    assert!(matches!(f.view(handle, 41, 1, None), Seen::Coming));
    f.settle();
    // (The texture's first level is the file's third.)
    assert_eq!(b.said(), [(40, 3, Some((0, u32::MAX)), false), (41, 1, Some((0, u32::MAX)), false)]);
    b.holds(handle, &file, 2);
    let Seen::Here { what: Some(now), coming: false } = f.view(handle, 42, 1, Some(&[0, 4, 0x1688, 0, 3, 2, 0, 0, 0, 0])) else { panic!("it is there") };
    assert_eq!([0, 4, 5].map(|n| now.words[n]), [98, 1, 2]);
    println!("{}", f.line());
    b.quiet();
}

/// The engine asks for finer levels of a texture that lies in one place, and for fewer. What the card has already is not read again.
#[test]
fn a_texture_gets_finer_and_coarser_in_its_place() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 1024, 1024, 1, 11, 98), 2);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::InPlace, 4, Some(1)));
    b.read(handle, 0, &file.tiled[..file.layout.bytes_from(4) as usize], true);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 4);
    // A view that asks for the finest has the finest there is.
    assert!(matches!(f.view(handle, 9, 1, Some(&view_from(1))), Seen::Here { what: Some(_), coming: false }));

    let (from, to) = file.levels(1, 4, 0);
    p.set_levels(handle, 1);
    assert!(p.wants_reads(handle));
    b.read(handle, from, &file.tiled[from as usize..to as usize], true);
    b.holds(handle, &file, 4);
    p.issued(handle);
    assert!(matches!(f.view(handle, 9, 1, Some(&view_from(1))), Seen::Here { what: Some(_), coming: true }));
    f.settle();
    b.holds(handle, &file, 1);
    let fine = b.texture(handle).expect("a texture");
    assert_eq!(b.said(), [(9, 1, Some((0, u32::MAX)), false)]);

    p.set_levels(handle, 5);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 5);
    // The same levels again are on the card still, even for another handle.
    p.set_levels(handle, 1);
    assert!(!p.wants_reads(handle));
    p.not_read(to - from);
    p.issued(handle);
    f.settle();
    assert!(Arc::ptr_eq(&fine, &b.texture(handle).expect("a texture")));
    let other = p.hand_out(&file.range(Kind::Whole, 1, Some(1)));
    assert!(!p.wants_reads(other));
    p.issued(other);
    f.settle();
    assert!(Arc::ptr_eq(&fine, &b.texture(other).expect("a texture")));
    b.holds(other, &file, 1);

    // Given up, both: its last frames over, the slot is told, and the memory is free as soon as nobody keeps the texture for later.
    p.release(handle);
    p.release(other);
    assert!(matches!(f.view(handle, 9, 2, None), Seen::Nothing));
    (0..FRAMES).for_each(|_| f.frame());
    assert_eq!(*lock(&b.slots.left), [(9, 1)]);
    drop(fine);
    let kept = f.books().store.kept_bytes;
    assert!(kept > 0);
    assert!(f.books().store.trim(0) > 0);
    f.settle();
    let (all, free) = f.card.memory();
    assert_eq!(all, free);
    println!("{}", f.line());
    b.quiet();
}

#[test]
fn reads_that_fail_leave_what_was_there() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 512, 512, 1, 10, 71), 3);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::InPlace, 3, None));
    b.read(handle, 0, &file.tiled[..file.layout.bytes_from(3) as usize], false);
    p.issued(handle);
    f.settle();
    assert!(b.texture(handle).is_none() && !p.reads_pending(handle));
    // The levels in front of those that never came are worth nothing by themselves ...
    let (from, to) = file.levels(2, 3, 0);
    p.set_levels(handle, 2);
    b.read(handle, from, &file.tiled[from as usize..to as usize], true);
    p.issued(handle);
    f.settle();
    assert!(b.texture(handle).is_none());
    // ... but a read of everything brings those too.
    p.set_levels(handle, 0);
    b.read(handle, 0, &file.tiled, true);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 0);
    // And if one fails now, the picture stays.
    p.set_levels(handle, 2);
    p.issued(handle);
    p.set_levels(handle, 1);
    let (from, to) = file.levels(1, 2, 0);
    b.read(handle, from, &file.tiled[from as usize..to as usize], false);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 2);
    b.quiet();
}

/// The levels from `first` on are read for a handle that has none.
fn read_all_from(b: &Bench, handle: u64, file: &File, first: u32) {
    b.read(handle, 0, &file.tiled[..file.layout.bytes_from(first) as usize], true);
    b.port.issued(handle);
}

/// Those from `first` up to `end` are read for one that has the others.
fn read_levels(b: &Bench, handle: u64, file: &File, first: u32, end: u32) {
    let (from, to) = file.levels(first, end, 0);
    b.port.set_levels(handle, first);
    b.read(handle, from, &file.tiled[from as usize..to as usize], true);
    b.port.issued(handle);
}

/// A texture the card has no memory for waits until there is some, and the finer one that takes its levels over waits behind it.
#[test]
fn a_texture_without_memory_waits_for_some() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 512, 512, 1, 10, 71), 9);
    let f = &b.port;
    f.card.has_none(true, Duration::from_secs(600));
    let handle = f.hand_out(&file.range(Kind::InPlace, 4, None));
    read_all_from(&b, handle, &file, 4);
    read_levels(&b, handle, &file, 2, 4);
    let mut worker = Worker::default();
    for _ in 0..3 {
        worker.turn(&f.card, &mut |d| f.done(d));
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(b.texture(handle).is_none() && !worker.idle(&f.card), "it was given up");
    f.card.has_none(false, Duration::from_secs(600));
    while !worker.idle(&f.card) {
        worker.turn(&f.card, &mut |d| f.done(d));
        worker.wait(&f.card);
    }
    b.holds(handle, &file, 2);
    b.quiet();
}

/// When there is no memory for too long, the handle has what it had before: nothing is made of levels that are not there, nobody finds them by their name,
/// and whoever asks again gets them.
#[test]
fn a_texture_that_came_to_nothing_is_nothing_to_build_on() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 512, 512, 1, 10, 71), 9);
    let f = &b.port;
    let handle = f.hand_out(&file.range(Kind::InPlace, 4, Some(1)));
    f.card.has_none(true, Duration::ZERO);
    read_all_from(&b, handle, &file, 4);
    f.settle();
    f.card.has_none(false, Duration::ZERO);
    read_levels(&b, handle, &file, 2, 4);
    f.settle();
    assert!(b.texture(handle).is_none(), "its coarser levels are not there");
    assert!(f.wants_reads(f.hand_out(&file.range(Kind::InPlace, 4, Some(1)))), "it was found by its name");
    f.set_levels(handle, 0);
    read_all_from(&b, handle, &file, 0);
    f.settle();
    b.holds(handle, &file, 0);
    // What it shows stays, and the next one takes its levels over from that.
    f.set_levels(handle, 2);
    f.issued(handle);
    f.settle();
    f.books().store.trim(0);
    f.card.has_none(true, Duration::ZERO);
    read_levels(&b, handle, &file, 1, 2);
    f.settle();
    b.holds(handle, &file, 2);
    f.card.has_none(false, Duration::ZERO);
    read_levels(&b, handle, &file, 0, 2);
    f.settle();
    b.holds(handle, &file, 0);
    println!("{}", f.line());
    b.quiet();
}

/// What lies in the title's memory and came to nothing is read again without a word of the title's.
#[test]
fn a_texture_in_the_titles_memory_that_came_to_nothing_comes_again() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 300, 200, 1, 9, 28), 74);
    let f = &b.port;
    f.card.has_none(true, Duration::ZERO);
    let handle = f.plain(file.tiled.as_ptr() as u64, &file.key).expect("a handle");
    assert!(matches!(f.view(handle, 5, 1, Some(&view_from(0))), Seen::Coming));
    f.settle();
    assert!(b.texture(handle).is_none());
    f.card.has_none(false, Duration::ZERO);
    for _ in 0..2 {
        f.look_over();
        f.settle();
    }
    b.holds(handle, &file, 0);
    b.quiet();
}

/// Slices are read one by one; some cubes are described as smaller ones when they have fewer levels; a volume's slices share their tiles.
#[test]
fn arrays_cubes_and_volumes_come_as_the_engine_reads_them() {
    let Some(b) = Bench::new() else { return };
    let (p, f) = (&b.port, &b.port);
    let array = File::new(described(3, 512, 512, 3, 10, 98), 4);
    let handle = p.hand_out(&array.range(Kind::InPlace, 3, None));
    let all = |first: u32, end: u32| {
        for slice in [2, 0, 1] {
            let (from, to) = array.levels(first, end, slice);
            b.read(handle, from, &array.tiled[from as usize..to as usize], true);
        }
    };
    all(3, 10);
    p.issued(handle);
    p.set_levels(handle, 1);
    all(1, 3);
    p.issued(handle);
    f.settle();
    b.holds(handle, &array, 1);

    let cube = File::new(described(3, 256, 256, 6, 9, 95), 5);
    let smaller = {
        let mut k = cube.key;
        (k[4], k[6], k[7]) = (64, 64, 6 | 7 << 16);
        File::new(k, 6)
    };
    let range = Range { shifted: true, ..cube.range(Kind::Whole, 2, None) };
    let handle = p.hand_out(&range);
    b.read(handle, 0, &smaller.tiled, true);
    p.issued(handle);
    f.settle();
    let tex = b.texture(handle).expect("a cube");
    for level in 0..7 {
        let want: Vec<u8> = (0..6).flat_map(|s| smaller.pieces[&(level, s)].clone()).collect();
        assert!(f.card.read(&tex, &cube.layout, level + 2).expect("read back") == want, "level {level} of the cube");
    }
    let Seen::Here { what: Some(t), .. } = f.view(handle, 5, 1, Some(&[0, 9, 0x1688, 0, 2, 7, 0, 0, 0, 0])) else { panic!("a cube's view") };
    assert_eq!([1, 4, 5].map(|n| t.words[n]), [9, 0, 7]);

    let volume = File::new(described(4, 64, 64, 32, 7, 28), 7);
    let handle = p.hand_out(&volume.range(Kind::Whole, 0, None));
    b.read(handle, 0, &volume.tiled, true);
    p.issued(handle);
    f.settle();
    b.holds(handle, &volume, 0);
    println!("{}", f.line());
    b.quiet();
}

/// Textures that come whole with their resource: the title's memory is free at once, its functions that look into the bytes are answered, and the
/// texture lives as long as something of the title's names it.
#[test]
fn a_loaded_texture_lives_as_long_as_something_names_it() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 99), 8);
    let (p, f) = (&b.port, &b.port);
    let load = || {
        let bytes = file.tiled.clone();
        let handle = p.hand_out_loaded(&Loaded { desc: file.key, memory: bytes.as_ptr() as usize, size: bytes.len() as u64, row_prefix_len: 4096 });
        drop(bytes);
        handle
    };
    let handle = load();
    assert!(p.is_loaded(handle) && matches!(f.view(handle, 70, 1, None), Seen::Coming));
    assert_eq!(p.memory_start(handle, 4096).as_deref(), Ok(&file.tiled[..4096]));
    f.settle();
    b.holds(handle, &file, 0);
    assert_eq!(b.said().len(), 1);
    let before = slow::noted(On::Images);
    let image = p.level_image(handle, 2).expect("an image");
    assert!(slow::noted(On::Images) > before, "a frame that waited for it says so");
    assert_eq!((image.width, image.height, image.row_bytes, image.rows), (64, 64, 256, 16));
    assert!(image.bytes[..] == file.pieces[&(2, 0)][..]);

    p.field_names(handle, true);
    let mut asked = file.key;
    asked[11] = 0;
    assert!(matches!(f.object_asked(handle, &asked), Asked::Given), "how it lies in memory may be left out");
    asked[8] = 98;
    assert!(matches!(f.object_asked(handle, &asked), Asked::Refused));
    assert!(p.level_image(handle, 2).is_none(), "the title may have written into its object");
    p.field_names(handle, false);
    assert!(p.is_loaded(handle));
    f.object_gone(handle);
    assert!(!p.is_loaded(handle) && f.now(handle, None, Duration::ZERO).is_none());
    // One that ends before the card has it comes to nothing, and nobody is told of it.
    let handle = load();
    assert!(matches!(f.view(handle, 71, 1, None), Seen::Coming));
    p.field_names(handle, false);
    f.settle();
    assert!(b.said().is_empty());
    assert_eq!(f.counts.stale.load(Relaxed), 0);
    println!("{}", f.line());
    b.quiet();
}

/// Work that reads a texture on its way waits for it, and nobody waits for one that is not.
/// A texture in the title's own memory: it is what lies there when somebody asks for it, and again whenever the title says that it wrote it.
#[test]
fn a_texture_in_the_titles_memory_follows_what_the_title_writes() {
    let Some(b) = Bench::new() else { return };
    let f = &b.port;
    let files: Vec<File> = (0..4).map(|n| File::new(described(3, 300, 200, 1, 9, 28), 70 + n)).collect();
    let mut memory = files[0].tiled.clone();
    let at = memory.as_ptr() as u64;
    let key = files[0].key;
    assert_eq!((f.known(at, &key), f.plain(0, &key)), (None, None));
    let handle = f.plain(at, &key).expect("a handle");
    assert_eq!((f.plain(at, &key), f.known(at, &key)), (Some(handle), Some(handle)), "one for all who ask");
    assert!(matches!(f.view(handle, 5, 1, Some(&view_from(0))), Seen::Coming));
    f.settle();
    b.holds(handle, &files[0], 0);
    assert_eq!(b.said(), [(5, 1, Some((0, u32::MAX)), false)]);
    // Written anew: whoever shows it is told to wait first, and the older one stays whole as long as somebody has it.
    let first = b.texture(handle).expect("the first");
    memory.copy_from_slice(&files[1].tiled);
    b.port.memory_written(at);
    assert_eq!(lock(&b.slots.awaited).drain(..).collect::<Vec<_>>(), [(5, 1)]);
    assert!(matches!(f.view(handle, 6, 1, None), Seen::Here { coming: true, .. }));
    // (And once more before that one is there.)
    memory.copy_from_slice(&files[2].tiled);
    b.port.memory_written(at);
    f.settle();
    b.holds(handle, &files[2], 0);
    let said = b.said();
    assert!(said.contains(&(5, 1, Some((0, u32::MAX)), false)) && said.iter().any(|s| s.0 == 6 && !s.3), "{said:?}");
    assert!(!Arc::ptr_eq(&first, &b.texture(handle).expect("another")));
    // The same bytes again are no new texture, but whoever waits is told.
    let made = b.texture(handle).expect("the last");
    b.port.memory_written(at);
    f.settle();
    assert!(Arc::ptr_eq(&made, &b.texture(handle).expect("the same")) && b.said().iter().all(|s| !s.3 && s.0 >= 5));
    // A write nobody tells of is seen when it was there twice.
    memory.copy_from_slice(&files[3].tiled);
    f.look_over();
    f.settle();
    b.holds(handle, &files[2], 0);
    f.look_over();
    f.settle();
    b.holds(handle, &files[3], 0);
    assert_eq!(f.counts.unsaid.load(Relaxed), 1);
    // Its object goes: what is in the memory then is of no interest until somebody asks again.
    f.memory_left(at);
    memory.copy_from_slice(&files[0].tiled);
    for _ in 0..3 {
        f.look_over();
    }
    f.settle();
    b.holds(handle, &files[3], 0);
    assert_eq!(f.plain(at, &key), Some(handle));
    f.settle();
    b.holds(handle, &files[0], 0);
    // No slot shows it any more: it is forgotten after a while. Memory that cannot be read shows nothing, and nobody waits for it for ever.
    lock(&b.slots.turns).extend([(5, 2), (6, 2)]);
    f.look_over();
    f.frame.fetch_add(ALONE - 1, Relaxed);
    f.look_over();
    assert_eq!(f.known(at, &key), Some(handle));
    f.frame.fetch_add(1, Relaxed);
    f.look_over();
    assert_eq!(f.known(at, &key), None);
    b.said();
    let nowhere = f.plain(0x10000, &key).expect("a handle");
    assert!(matches!(f.view(nowhere, 9, 1, None), Seen::Coming));
    f.settle();
    assert_eq!(b.said(), [(9, 1, None, false)]);
    assert!(f.now(nowhere, None, Duration::from_millis(1)).is_none());
    assert!(b.gpu.complaints().is_empty());
}

/// What each slot heard last: the texture it shows, and whether it waits for another.
#[derive(Default)]
struct Last(Mutex<[(Option<ID3D12Resource>, bool); 6]>, AtomicU64);

impl Last {
    /// Somebody else has the slot for a while, as a thread that writes a view into it does.
    fn held_up(&self) {
        let n = self.1.fetch_add(1, Relaxed).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52;
        if n < 512 {
            (0..n * 32).for_each(|_| std::hint::spin_loop());
        }
    }
}

impl Shows for Last {
    fn there(&self, _: u32, _: u32) -> bool {
        true
    }
    fn arrived(&self, slot: u32, _: u32, now: &dyn Fn() -> Seen) {
        self.held_up();
        let its = &mut lock(&self.0)[slot as usize];
        match now() {
            Seen::Here { what, coming } => *its = (what.map(|t| t.resource().clone()), coming),
            Seen::Coming => its.1 = true,
            Seen::Nothing => *its = (None, false),
        }
    }
    fn left(&self, _: u32, _: u32) {}
    fn awaited(&self, slot: u32, _: u32, now: &dyn Fn() -> bool) {
        self.held_up();
        let its = &mut lock(&self.0)[slot as usize];
        if now() {
            its.1 = true;
        }
    }
}

/// The title writes a texture again and again while threads bring it. Whenever it pauses, every slot shows what was written last and waits for nothing.
#[test]
fn the_last_word_is_the_last_write() {
    const SLOTS: u32 = 6;
    let Some(gpu) = Gpu::get() else { return };
    let files = Files::new(&gpu.device).expect("the books");
    let last = Arc::new(Last::default());
    let weak: Weak<Last> = Arc::downgrade(&last);
    files.shown_by(weak);
    let port = files.clone();
    let pictures: Vec<File> = (0..2).map(|n| File::new(described(3, 16, 16, 1, 1, 28), 90 + n)).collect();
    let memory = pictures[0].tiled.clone();
    let at = memory.as_ptr() as u64;
    let handle = files.plain(at, &pictures[0].key).expect("a handle");
    for slot in 0..SLOTS {
        files.view(handle, slot, 1, None);
    }
    let stop = AtomicBool::new(false);
    let mut wrong = Vec::new();
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                while !stop.load(Relaxed) {
                    let next = lock(&files.loads.0).pop_front();
                    match next {
                        Some(l) => files.lay(&l),
                        None => std::thread::yield_now(),
                    }
                }
            });
        }
        s.spawn(|| {
            let mut worker = Worker::default();
            while !stop.load(Relaxed) {
                worker.turn(&files.card, &mut |d| files.done(d));
                std::thread::yield_now();
            }
        });
        for n in 0..1500usize {
            for k in 0..1 + n % 4 {
                let new = &pictures[(n + k) % 2].tiled;
                // SAFETY: the test's own memory, which the threads only read through Windows.
                unsafe { std::ptr::copy_nonoverlapping(new.as_ptr(), at as *mut u8, new.len()) };
                port.memory_written(at);
                (0..(n * 7 + k * 13) % 40).for_each(|_| std::hint::spin_loop());
            }
            let right = || {
                let shown = files.books().get(handle).filter(|r| r.flying == 0).and_then(|r| r.shown.clone()).and_then(|t| t.there()).map(|t| t.resource.clone());
                shown.is_some() && lock(&last.0).iter().all(|(what, coming)| !coming && *what == shown)
            };
            let began = Instant::now();
            while !right() && began.elapsed() < Duration::from_millis(500) {
                std::thread::yield_now();
            }
            if !right() {
                wrong.push((n, lock(&last.0).iter().map(|l| l.1).collect::<Vec<_>>()));
                if wrong.len() == 8 {
                    break;
                }
            }
        }
        stop.store(true, Relaxed);
    });
    assert!(wrong.is_empty(), "rounds after which a slot still waited (true) or showed an older one: {wrong:?}");
    assert_eq!(gpu.complaints(), Vec::<String>::new());
}

#[test]
fn whoever_needs_a_texture_on_its_way_waits_for_it() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 1024, 512, 1, 11, 98), 9);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::Whole, 0, None));
    let began = Instant::now();
    assert!(f.now(handle, None, Duration::from_secs(5)).is_none() && began.elapsed() < Duration::from_secs(1));
    b.read(handle, 0, &file.tiled, true);
    p.issued(handle);
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            f.settle();
        });
        assert!(f.now(handle, None, Duration::from_secs(5)).is_some());
    });
    assert!(f.now(handle, None, Duration::ZERO).is_some());
    b.quiet();
}

#[test]
fn landed_pieces_are_counted_once() {
    let mut l = Landed::default();
    for (from, to, all) in [(10, 20, 10), (30, 40, 20), (15, 32, 30), (0, 10, 40), (0, 40, 40), (50, 60, 50), (40, 50, 60)] {
        l.add(from, to);
        assert_eq!(l.bytes, all, "after {from}..{to}");
    }
    assert_eq!(l.pieces, BTreeMap::from([(0, 60)]));
}

#[test]
fn blocks_of_memory_are_used_again() {
    let all = Arc::new(Blocks::default());
    let at = {
        let b = all.take(5000);
        // SAFETY: as many bytes as were asked for.
        unsafe { std::ptr::write_bytes(b.at as *mut u8, 7, 5000) };
        b.at
    };
    assert_eq!((all.take(8192).at, lock(&all.0).1), (at, 0));
    let other = all.take(1);
    assert_ne!(other.at, at);
    drop(other);
    assert_eq!(lock(&all.0).1, 8192 + 4096);
}

#[test]
fn kept_floor_holds_while_close_headroom_remains() {
    const MIB: u64 = 1 << 20;
    // 6 GB RTX 4050 WDDM budget (5,152 MiB): dynamic reserve = 644 MiB, floor = 160 MiB, close = 224 MiB.
    let budget6 = 5_152 * MIB;
    assert_eq!(reserve_for(budget6), 644 * MIB);
    // Plenty of room: others = 3,500 MiB -> plenty = 5152 - 644 - 3500 = 1008 MiB > 160 MiB floor.
    assert_eq!(may_stay(budget6, 3_500 * MIB, FLOOR_TIGHT, CLOSE_TIGHT), 1_008 * MIB);
    // Tight (others = 4,600 MiB): plenty = 0, but budget - close - others = 328 MiB >= 160 MiB -> keeps 160 MiB floor.
    assert_eq!(may_stay(budget6, 4_600 * MIB, FLOOR_TIGHT, CLOSE_TIGHT), 160 * MIB);
    // Very tight (others = 4,846 MiB): budget - close - others = 82 MiB -> keeps 82 MiB.
    assert_eq!(may_stay(budget6, 4_846 * MIB, FLOOR_TIGHT, CLOSE_TIGHT), 82 * MIB);
    // Over close margin (others = 4,950 MiB): 0 kept.
    assert_eq!(may_stay(budget6, 4_950 * MIB, FLOOR_TIGHT, CLOSE_TIGHT), 0);
    // 16 GB card: reserve clamps to 1 GiB, Visix floor = 384 MiB, close = 256 MiB.
    let budget16 = 15_000 * MIB;
    assert_eq!(reserve_for(budget16), 1_024 * MIB);
    assert_eq!(may_stay(budget16, 14_300 * MIB, FLOOR, CLOSE), 384 * MIB);
    // LARP_KEPT_FLOOR_MB parsing & clamping.
    assert_eq!(floor_from(None, FLOOR_TIGHT), FLOOR_TIGHT);
    assert_eq!(floor_from(Some("0"), FLOOR_TIGHT), 0);
    assert_eq!(floor_from(Some(" 512 "), FLOOR_TIGHT), 512 * MIB);
    assert_eq!(floor_from(Some("99999"), FLOOR_TIGHT), 4096 * MIB);
    assert_eq!(floor_from(Some("bad"), FLOOR_TIGHT), FLOOR_TIGHT);
    // 4 GB card uses tighter 80 MiB idle kept-texture floor without changing 6 GB (160 MiB) or 8 GB+ (384 MiB).
    assert_eq!(default_floor_for(true, true), 80 * MIB);
    assert_eq!(default_floor_for(false, true), 160 * MIB);
    assert_eq!(default_floor_for(false, false), 384 * MIB);
}
