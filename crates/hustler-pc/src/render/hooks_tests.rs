// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The engine's functions as the engine calls them: an image of the test's with a function at every place the hooks go to, each beginning as
//! the engine's does; the hooks put in; calls through them.
use std::sync::Mutex;

use super::super::super::screen::{Asked, Screen};
use super::super::super::{hooks, objects, objects::tests::call, on256, rings, submit::Submission};
use super::*;
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc};

/// What was called of the functions as they were: the place and the first five arguments, the fourth as a floating-point one.
static CALLS: Mutex<Vec<(usize, [u64; 5])>> = Mutex::new(Vec::new());

fn calls() -> Vec<(usize, [u64; 5])> {
    std::mem::take(&mut *CALLS.lock().unwrap())
}

/// Every function as it was ends here, with its place in `r10`: writes down which was called with what, and answers 0x101.
#[unsafe(naked)]
unsafe extern "system" fn was_called() {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 96",
        "mov [rsp + 40], rcx",
        "mov [rsp + 48], rdx",
        "mov [rsp + 56], r8",
        "movq [rsp + 64], xmm3",
        // (The caller's fifth argument: behind the return address and its 32 bytes.)
        "mov rax, [rbp + 48]",
        "mov [rsp + 72], rax",
        "lea rdx, [rsp + 40]",
        "mov rcx, r10",
        "call {note}",
        "leave",
        "ret",
        note = sym note,
    )
}

extern "system" fn note(place: usize, arguments: *const [u64; 5]) -> u64 {
    // SAFETY: five words on the caller's stack.
    let arguments = unsafe { arguments.read() };
    if place == CREATE {
        // SAFETY: what a buffer is made with, if anything.
        *MADE_WITH.lock().unwrap() = if arguments[1] == 0 { [0; 3] } else { unsafe { get(arguments[1] as usize) } };
    }
    CALLS.lock().unwrap().push((place, arguments));
    0x101
}
/// What the last buffer was made with.
static MADE_WITH: Mutex<[usize; 3]> = Mutex::new([0; 3]);

/// Code that takes back what a function's first instructions did, and goes on to [`was_called`].
fn undone(entry: &[u8], place: usize) -> Vec<u8> {
    let (mut pushed, mut room, mut i) = (Vec::new(), 0u8, 0);
    let mut code = entry.to_vec();
    while i < entry.len() {
        match entry[i..] {
            [0x41, r @ 0x50..=0x57, ..] => {
                pushed.push(vec![0x41, r + 8]);
                i += 2;
            }
            [r @ 0x50..=0x57, ..] => {
                pushed.push(vec![r + 8]);
                i += 1;
            }
            [0x48, 0x83, 0xEC, n, ..] => {
                room = n;
                i += 4;
            }
            // mov r9, rcx: nobody misses it. (Its fourth argument is none.) test r8, r8.
            [0x49, 0x89, 0xC9, ..] | [0x4D, 0x85, 0xC0, ..] => i += 3,
            // test dl, dl
            [0x84, 0xD2, ..] => i += 2,
            // lea rax, [r8 + 56]
            [0x49, 0x8D, 0x40, 0x38, ..] => i += 4,
            // mov r8, rcx; mov rcx, [rcx + 16]
            [0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10] => {
                code.extend([0x4C, 0x89, 0xC1]);
                i += 7;
            }
            _ => panic!("{entry:02x?} at {i}"),
        }
    }
    if room != 0 {
        code.extend([0x48, 0x83, 0xC4, room]);
    }
    pushed.iter().rev().for_each(|p| code.extend(p));
    code.extend([0x49, 0xBA]);
    code.extend(place.to_le_bytes());
    code.extend([0x49, 0xBB]);
    let goes_to = if place == OF_FILE { registers as *const () } else { was_called as *const () };
    code.extend((goes_to as usize).to_le_bytes());
    code.extend([0x41, 0xFF, 0xE3]);
    code
}

/// The engine's function that writes down a file's structure: its entry is the test's.
static ENTRY: AtomicUsize = AtomicUsize::new(0);
#[allow(clippy::too_many_arguments, reason = "the engine's")]
extern "system" fn registers(
    a: u64, _: u64, _: u64, _: u64, e: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, u: u64,
) -> usize {
    assert_eq!((a, e, u), (1, 5, 21));
    ENTRY.load(Relaxed)
}

/// An image with the functions of a table and room for variables at some places.
fn image(functions: &[(usize, &'static [u8], bool)], variables: &[usize]) -> usize {
    const SIZE: usize = 0xB00_0000;
    // SAFETY: a reservation of our own, and pages of it.
    unsafe {
        let base = VirtualAlloc(None, SIZE, MEM_RESERVE, PAGE_READWRITE) as usize;
        assert_ne!(base, 0);
        let page = |at: usize, how| assert!(!VirtualAlloc(Some((base + at) as *const _), 0x100, MEM_COMMIT, how).is_null());
        variables.iter().for_each(|&at| page(at, PAGE_READWRITE));
        for &(rva, entry, kept) in functions {
            page(rva, PAGE_EXECUTE_READWRITE);
            // A function that is gone for good must never run: traps behind its beginning.
            let code = if kept { undone(entry, rva) } else { [entry, &[0xCC; 16]].concat() };
            std::ptr::copy_nonoverlapping(code.as_ptr(), (base + rva) as *mut u8, code.len());
        }
        base
    }
}

/// Adds the first root constant to a word.
const ADDS: &str = "
    cbuffer W : register(b0) { uint4 w[1]; };
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(1, 1, 1)] void main() { o.InterlockedAdd(0, w[0].x); }";

static BASE: AtomicUsize = AtomicUsize::new(0);

/// The function at a place of the image, to be called with a signature.
macro_rules! at_place {
    ($place:expr, fn($($t:ty),*) $(-> $r:ty)?) => {
        // SAFETY: a function of the image, with these arguments.
        unsafe { std::mem::transmute::<usize, extern "system" fn($($t),*) $(-> $r)?>(BASE.load(Relaxed) + $place) }
    };
}

const DISPATCH: usize = 0x5_6A20;
const DRAW: usize = 0xB_FA70;
const SEGMENT_END: usize = 0x5_7300;
const FLUSH: usize = 0x4E3_4020;
const FIRST_USE: usize = 0x4DB_D700;
const WAIT: usize = 0x248_4AD0;
/// The engine counts a frame; the job it then starts.
const COUNTS: usize = 0x30_2810;
const FRAME_DONE: usize = 0x267_8250;
const QUEUE_AWAITED: usize = 0x4FB_0A90;
const COUNTED: usize = 0x75E_75D0;
const VIEW_GIVEN_BACK: usize = 0x4FB_0580;
const VIEW_POOL: usize = 0x75E_74E0;
const COUNT: usize = 0x689_1A00;
const TAKE: usize = 0x18_8430;
const VIEW: usize = 0x4EC_C830;
const TABLE_VIEW: usize = 0x4FD_2B50;
const TABLE_UNORDERED: usize = 0x4FD_2C60;
const TABLE_CONSTANTS: usize = 0x4FD_2BF0;
const TABLE_BYTES: usize = 0x4E3_1BB0;
const ARENA_SET: usize = 0x247_AC20;
/// The engine's variables with the three parts of the block of the frames' data; their lengths are five words on.
const FRAMES: usize = 0x75D_F140;
const CREATE: usize = 0x6_DC20;
const UNLOCK: usize = 0x4E8_ABE0;
const RELEASE: usize = 0x4FA_FDB0;
const QUERY_END: usize = 0x248_2AE0;
const FRAME_END: usize = 0x248_46D0;
const STRUCTURE_MEMORY: usize = 0x7_5440;
const STRUCTURE_MEMORY_BACK: usize = 0xBF_AFB0;
const STRETCH: usize = 0x5B1_A6E0;
const OF_FILE: usize = 0x29_1A00;
const GONE: usize = 0xBF_AEA0;
const FLAGS: usize = 0x55A_CEB0;
const BUILD: usize = 0x249_0110;
const MAKE_SMALL: usize = 0x249_08F0;
const UNPACK: usize = 0x249_0A20;
/// The import of a structure's sizes; the lists of structures to be given back; which half of the transient records is filled, and how far.
const SIZES: usize = 0x679_3F98;
const LISTS_GONE: usize = 0x840_A4D4;
const TRANSIENT: usize = 0x75A_4810;
const TRANSIENT_HALF: usize = 0x75A_4824;
/// A function with the copy of a file's structure in it: `sub rsp, 40`, the call, `add rsp, 40`, `ret`.
const COPIES: usize = 0x4EE_17BD - 4;
const COPIES_CODE: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x9E, 0xED, 0x05, 0x01, 0x48, 0x83, 0xC4, 0x28, 0xC3];

/// The engine's allocator for buffers: what it was asked for last, and what it gives.
const MEMORY: usize = 0x247_4690;
/// The size the second part of the frames' data is to have; what lays the block out, and what shares it out.
const FRAMES_WANTED: usize = 0xA94_3918;
const FRAMES_LAID_OUT: usize = 0x5C5_FF00;
const FRAMES_SHARED_OUT: usize = 0xCC_8170;
/// Room for a material's constants, and the variables of their pool. A page of the frames' memory.
const MATERIAL_ROOM: usize = 0xF_9F00;
const MATERIALS: usize = 0x760_E158;
const PAGE: usize = 0x49B0;
/// The frame heaps: what has them begin anew, and the function that calls it with every frame; how far each is used.
const HEAPS_TURN: usize = 0x267_84B0;
const HEAPS_TURN_CODE: &[u8] = &[0x48, 0x83, 0xEC, 0x28];
const HEAPS_TURNED: usize = 0x267_86C0;
const HEAPS_TURNED_CODE: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0xE7, 0xFD, 0xFF, 0xFF, 0x48, 0x83, 0xC4, 0x28, 0xC3];
const HEAPS_TURNED_TOO: usize = 0x267_8480;
const HEAPS_TURNED_TOO_CODE: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x27, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0xC3];
const FRAME_HEAPS: usize = 0x77A_E340;
const FRAME_HEAPS_AT: usize = 0x77A_E310;
const LASTING: usize = 0x77A_E390;
/// What describes a draw, and a function that calls it as the engine does, with a fifth argument (`mov qword ptr [rsp + 32], 5`).
const DESCRIBE_DRAW: usize = 0x35A_3B80;
const DESCRIBES: usize = 0x1_3A73 - 13;
const DESCRIBES_CODE: &[u8] =
    &[0x48, 0x83, 0xEC, 0x28, 0x48, 0xC7, 0x44, 0x24, 0x20, 5, 0, 0, 0, 0xE8, 0x08, 0x01, 0x59, 0x03, 0x48, 0x83, 0xC4, 0x28, 0xC3];
static ASKED: Mutex<[u32; 4]> = Mutex::new([0; 4]);
static GIVES: AtomicUsize = AtomicUsize::new(0);
extern "system" fn memory(card: u32, processor: u32, bytes: u32, align: u32) -> usize {
    *ASKED.lock().unwrap() = [card, processor, bytes, align];
    GIVES.load(Relaxed)
}

/// What a pass does when the engine calls it back before a dispatch: it uses a texture, has barriers flushed, and (which it may not) draws.
extern "system" fn call_back(ctx: usize, _: u64, texture: usize) {
    let range = [0u16, 0, 0xf000];
    at_place!(FIRST_USE, fn(usize, u64, usize, *const [u16; 3], u64) -> u64)(ctx, 1, texture, &range, 5);
    let b = ctx + engine::GRAPHICS_BLOCK;
    put(b + block::GROUPS, [2u32, 1]);
    put(b + block::GROUP_COUNT, 1u32);
    at_place!(FLUSH, fn(usize))(b);
    at_place!(DRAW, fn(usize, u32, u32, u32))(ctx, 3, 1, 0);
}

#[test]
fn only_the_byte_of_a_yes_or_no_counts() {
    use crate::render::hooks::yes;
    assert!(yes(1) && yes(0xffff_ff01) && !yes(0) && !yes(0x1234_5600));
}

/// (One test: what the hooks lead to is there once in a process.)
#[test]
fn the_engines_calls_reach_the_recorder_and_its_own_functions_as_they_should() {
    let Some(code) = compiled("cs_6_6", ADDS) else { return };
    let data = Data {
        stage: COMPUTE,
        words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 0]],
        roots: [vec![], vec![], vec![ROOT_UAV]],
        ..Data::default()
    };
    let object = Object { programs: vec![(5, 0xadd)], parts: vec![] };
    let Some(mut d) = Desk::new("hooks", &[(0xadd, 3, 0, data.written(), code)], &[object]) else { return };
    let program = d.m.take(0x130);
    put(program + 0x108, [0xffu8; 4]);
    put(program + 0x10e, [CONSTANTS, 1]);
    put(program + 0x112, [ROOT_UAV, 1]);
    put(program + 0x120, 1usize);
    d.set(at::PROGRAM, program);
    let (_, constants, _, unordered) = Pipe::Compute.values();
    d.set(unordered, RESULTS);
    d.write(RESULTS, &[0]);
    let ctx = d.ctx;
    let b = ctx + engine::GRAPHICS_BLOCK;
    let sum = |d: &Desk| {
        let (buffer, at) = d.r.space.place(RESULTS).unwrap();
        u32::from_le_bytes(d.gpu.read_buffer(buffer, at, 4).try_into().unwrap())
    };
    let ran = |d: &Desk| d.ran.lock().unwrap().tokens.len();

    // With one function that is another than it should be nothing is put in.
    let functions = hooks::places();
    assert_eq!(functions.len(), 84);
    // (The engine's allocator is only called: it goes on to the test's.)
    let there = [&[0x48, 0xB8][..], &(memory as *const () as usize).to_le_bytes(), &[0xFF, 0xE0]].concat();
    let all = [functions, vec![(MEMORY, &*there.leak(), false), (COPIES, COPIES_CODE, false), (HEAPS_TURN, HEAPS_TURN_CODE, true), (HEAPS_TURNED_TOO, HEAPS_TURNED_TOO_CODE, false), (HEAPS_TURNED, HEAPS_TURNED_CODE, false), (DESCRIBE_DRAW, HEAPS_TURN_CODE, true), (DESCRIBES, DESCRIBES_CODE, false)]].concat();
    let all = [all, on256::places().into_iter().map(|(place, was)| (place, was, false)).collect()].concat();
    let all = [all, vec![(rings::STAMPED, rings::ENTRY, true)]].concat();
    let base = image(&all, &[0xA94_3AA8, 0xA94_37B0, 0x75E_7408, FRAMES, SIZES, LISTS_GONE, TRANSIENT, MATERIALS, FRAME_HEAPS, COUNTED, COUNT, VIEW_POOL]);
    BASE.store(base, Relaxed);
    put(base + 0xA94_3AA8, d.records);
    let lists = Arc::new(Submission::new(&d.gpu.device, d.gpu.queue.clone(), d.r.space.mapper().clone()).unwrap());
    let screen = Arc::new(Screen::new(&d.gpu.device, d.gpu.queue.clone(), d.r.textures.clone(), Box::new(Asked), |_| None, |_| Vec::new()).unwrap());
    let device: &'static _ = Box::leak(super::device::made(&d, lists.clone(), screen.clone(), base));
    // SAFETY: an image of ours nobody runs in, with the functions the table names.
    unsafe {
        let right = get::<u8>(base + FLUSH + 1);
        put(base + FLUSH + 1, 0u8);
        let refused = hooks::install(base, d.r.clone(), lists.clone(), screen.clone(), device).unwrap_err();
        assert!(refused.contains("flush"), "{refused}");
        assert_eq!(get::<u8>(base + DISPATCH), 0x41, "nothing was touched");
        put(base + FLUSH + 1, right);
        hooks::install(base, d.r.clone(), lists, screen, device).unwrap();
        assert_ne!(get::<u8>(base + DISPATCH), 0x41);
        // Room for constants is asked for on multiples of 256, wherever a number says so.
        let asked: Vec<_> = on256::places().iter().map(|&(place, was)| (was.len(), get::<u32>(base + place + 2))).filter(|a| a.0 == 6).collect();
        assert_eq!(asked, [(6, 256); 17]);
    }

    // Two dispatches; the segment's end sends them, then the engine's own function runs with what it was called with.
    let dispatch = at_place!(DISPATCH, fn(usize, u32, u32, u32));
    d.set(constants, 5u32);
    dispatch(ctx, 1, 1, 1);
    d.set(constants, 70u32);
    d.raise(engine::DISPATCH_MASK);
    dispatch(ctx, 1, 1, 1);
    assert_eq!((calls().len(), ran(&d), sum(&d)), (0, 0, 0));
    assert_eq!(at_place!(SEGMENT_END, fn(usize, usize, usize, f64, u64) -> u64)(b, 0x22, ctx, 1.5, 0x55), 0x101);
    assert_eq!(calls(), [(SEGMENT_END, [b as u64, 0x22, ctx as u64, 1.5f64.to_bits(), 0x55])]);
    assert_eq!((ran(&d), sum(&d)), (1, 75));
    // (The stand-in did not close the engine's list. A new one raises its own bits, so it is there before the pass raises one.)
    put(b + block::LIST, 0usize);
    take(b);

    // A pass that is called back in the middle of a dispatch.
    let texture = d.m.take(0x48);
    // (A buffer's: nothing is made for it.)
    put(texture + 0x20, api::buffer(HIGH, 16));
    d.set(at::CALLBACK, call_back as *const () as usize);
    d.set(at::CALLBACK_DATA, texture);
    d.raise(engine::CALL_BACK);
    dispatch(ctx, 1, 1, 1);
    let was = calls();
    assert_eq!(was.iter().map(|c| (c.0, c.1[0], c.1[1], c.1[2], c.1[4])).collect::<Vec<_>>(), [(FIRST_USE, ctx as u64, 1, texture as u64, 5)]);
    assert!(d.r.line().contains("draw inside another command of its context\", 1"), "{}", d.r.line());
    // SAFETY: the test's context.
    assert_eq!(unsafe { get::<u32>(b + block::GROUP_COUNT) }, 0);
    // The processor's word for the queue: there is none yet, then there is one.
    let word = AtomicU64::new(0);
    let (counts, done) = (at_place!(COUNTS, fn()), at_place!(FRAME_DONE, fn() -> u64));
    put(base + COUNT, 4u64);
    (counts(), assert_eq!(done(), 1));
    put(base + COUNTED, word.as_ptr() as usize);
    (counts(), assert_eq!(done(), 1));
    // SAFETY: the engine's count, in the test's image.
    assert_eq!((word.load(Relaxed), unsafe { get::<u64>(base + COUNT) }), (6, 6));
    assert!(calls().is_empty(), "the engine's own is not called");
    // The job copies a frame's heaps and the lasting data to the card, though the heaps have turned before it came.
    let read_too = d.arena + (1 << 20);
    for i in 1..4 {
        put(base + FRAME_HEAPS_AT + 8 * i, read_too + 0x2000 * i);
        put(base + FRAME_HEAPS + 8 * i, 0x7700_0000_0008u64);
        put(read_too + 0x2000 * i, [i as u32 * 0x1111, i as u32, 99]);
    }
    put(base + LASTING, [read_too + 0x9000, 4]);
    put(read_too + 0x9000, [0x7777u32, 99]);
    counts();
    // (The engine's own turn does nothing here: where the heaps are after it is written before.)
    for i in 1..4 {
        put(base + FRAME_HEAPS_AT + 8 * i, read_too + 0x2000 * i + 0x1000);
        put(base + FRAME_HEAPS + 8 * i, 0x7700_0000_0000u64);
    }
    at_place!(HEAPS_TURNED_TOO, fn())();
    assert_eq!(calls().iter().map(|c| c.0).collect::<Vec<_>>(), [HEAPS_TURN]);
    assert_eq!((word.load(Relaxed), done(), word.load(Relaxed)), (6, 1, 7));
    for (at, must) in [(0x2000, [0x1111, 1, 0]), (0x4000, [0x2222, 2, 0]), (0x6000, [0x3333, 3, 0]), (0x9000, [0x7777, 0, 0])] {
        let (window, from) = d.r.space.place(d.r.space.title_address((read_too + at) as u64)).unwrap();
        assert_eq!(d.gpu.read_buffer(window, from, 12), must.map(u32::to_le_bytes).concat(), "{at:#x}");
    }
    (1..4).for_each(|i| put(base + FRAME_HEAPS_AT + 8 * i, 0usize));
    put(base + LASTING, [0usize; 2]);
    // A thread of the engine's waits for a queue: it is as far already (its number stands above the count), then it comes to be.
    let fence = objects::fence(5);
    let awaited = at_place!(QUEUE_AWAITED, fn(usize, u64, u8));
    awaited(fence, 0x0b << 56 | 4, 0);
    let later = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(call!(fence, 0x50, 6u64 => u64), 0);
    });
    let began = std::time::Instant::now();
    awaited(fence, 0x0b << 56 | 6, 1);
    assert!(began.elapsed().as_millis() >= 15, "it was not waited for");
    later.join().unwrap();
    // A wait of the engine's: ours goes before it.
    at_place!(WAIT, fn(usize, u64, u64) -> u64)(b, 0x1234, 9);
    assert_eq!(calls().iter().map(|c| (c.0, c.1[0], c.1[1], c.1[2])).collect::<Vec<_>>(), [(WAIT, b as u64, 0x1234, 9)]);
    assert_eq!((ran(&d), sum(&d)), (2, 145));

    // What is only listened to runs as it was, too.
    let plain = |place: usize, first: usize, second: u64| {
        assert_eq!(at_place!(place, fn(usize, u64) -> u64)(first, second), 0x101, "{place:#x}");
        assert_eq!(calls().iter().map(|c| (c.0, c.1[0])).collect::<Vec<_>>(), [(place, first as u64)]);
    };
    plain(TAKE, b, 0);
    plain(VIEW, d.records + 32 * 40, 0);
    // Entries of a ready table, whose records the engine's functions have just written: the 41st to the 44th of the heap.
    let table = d.m.take(0x18);
    put(table + 0x10, d.records + 32 * 40);
    let entry = d.m.take(4);
    let (address, size) = (HIGH + 0x1000, 256);
    let constants = constant_record(address, size);
    d.write(address, &[1]);
    for (n, place) in [TABLE_VIEW, TABLE_UNORDERED, TABLE_BYTES, TABLE_CONSTANTS].into_iter().enumerate() {
        let word = (n as u32) << 16 | 0x8123;
        put(entry, word);
        put(d.records + 32 * (40 + n), constants);
        assert_eq!(d.r.views.va(40 + n as u32), 0);
        if place == TABLE_CONSTANTS {
            assert_eq!(at_place!(place, fn(usize, u32, usize) -> u64)(d.records + 32 * 40, word, 0x33), 0x101);
        } else {
            assert_eq!(at_place!(place, fn(usize, usize, usize) -> u64)(table, entry, 0x33), 0x101);
        }
        assert_eq!(calls().iter().map(|c| (c.0, c.1[2])).collect::<Vec<_>>(), [(place, 0x33)]);
        assert_eq!((d.r.views.va(40 + n as u32), size), (d.r.space.va(address), 256), "{place:#x}");
    }
    // The frames' data is laid out larger than the engine's settings say, and what is more goes to the materials' constants.
    let shares = d.m.of([1u32, 2, 3, 4, 5, 6, 7, 18 << 10, 9]);
    let share = at_place!(FRAMES_SHARED_OUT, fn(usize, u64, i32) -> u64);
    assert_eq!(share(shares, 5, 6), 0x101);
    // SAFETY: the test's own numbers.
    assert_eq!(unsafe { get::<[u32; 9]>(shares) }, [1, 2, 3, 4, 5, 6, 7, 18 << 10, 9], "nothing was made larger yet");
    put(base + FRAMES_WANTED, [47u64 << 20, 100 << 20]);
    assert_eq!(at_place!(FRAMES_LAID_OUT, fn() -> u64)(), 0x101);
    assert_eq!(share(shares, 5, 6), 0x101);
    // SAFETY: as above; the page of the variables.
    assert_eq!(unsafe { (get::<[u64; 2]>(base + FRAMES_WANTED), get::<[u32; 9]>(shares)) }, ([93 << 20, 100 << 20], [1, 2, 3, 4, 5, 6, 7, 64 << 10, 9]));
    let was = calls();
    assert_eq!(was.iter().map(|c| c.0).collect::<Vec<_>>(), [FRAMES_SHARED_OUT, FRAMES_LAID_OUT, FRAMES_SHARED_OUT]);
    assert_eq!(was[2].1[..3], [shares as u64, 5, 6]);
    // Room for a material's constants: the engine's own way before there is a pool, then ours.
    let material = at_place!(MATERIAL_ROOM, fn(usize, u64) -> u64);
    let to = d.m.of([7u64, 7]);
    assert_eq!(material(to, 48), 0x101);
    assert_eq!(calls().iter().map(|c| (c.0, c.1[0], c.1[1])).collect::<Vec<_>>(), [(MATERIAL_ROOM, to as u64, 48)]);
    let bits = d.m.of([u32::MAX; 64]);
    put(base + MATERIALS, [0x8000_0000u64, 2048 * 16, 0, bits as u64, 64 | 2048 << 32]);
    assert_eq!((material(to, 48), material(d.m.take(16), 16)), (0x8000_1000, 0x8000_1100));
    // SAFETY: as above.
    assert_eq!(unsafe { get::<[u64; 2]>(to) }, [0x8000_1000, 0]);
    // A page, and the frame heaps' turn.
    assert_eq!(at_place!(PAGE, fn(usize, usize, usize) -> u64)(1, 2, 3), 0x101);
    at_place!(HEAPS_TURNED, fn())();
    assert_eq!(calls().iter().map(|c| c.0).collect::<Vec<_>>(), [PAGE, HEAPS_TURN]);
    // The record of a draw reaches the card, though nobody says that it is written: in the part of the frames' data the processor reads too.
    let (draw, record) = (d.m.take(0x68), d.arena + (1 << 20) + 0x5c);
    put(draw + 0x60, record);
    put(record, [0xABCD_0001u32; 23]);
    at_place!(DESCRIBES, fn(usize, usize, u64, u64))(draw, 2, 3, 4);
    // (The fourth is written down where a floating-point one would be.)
    assert_eq!(calls().iter().map(|c| (c.0, [c.1[0], c.1[1], c.1[2], c.1[4]])).collect::<Vec<_>>(), [(DESCRIBE_DRAW, [draw as u64, 2, 3, 5])]);
    let (window, at) = d.r.space.place(d.r.space.title_address(record as u64)).unwrap();
    assert_eq!(d.gpu.read_buffer(window, at - 4, 100), [&[0; 4][..], &[1, 0, 0xCD, 0xAB].repeat(23), &[0; 4]].concat());
    // (There is an arena already: the engine keeps the memory it has.)
    let parts = [0x3000_0000usize, 0x3010_0000, 0x3030_0000];
    put(base + FRAMES, parts);
    put(base + FRAMES + 0x28, [0x10_0000usize, 0x20_0000, 0x40_0000]);
    plain(ARENA_SET, 0x3000_0000, 0x10_0000_0010);
    // SAFETY: the page of the variables.
    assert_eq!(unsafe { get::<[usize; 3]>(base + FRAMES) }, parts);
    let q = d.m.take(0x70);
    put(q + 0x3a, 2u8);
    put(q + 0x58, HIGH + 0x3000);
    at_place!(QUERY_END, fn(usize, usize, u32))(ctx, q, 1);
    // (What the card's clock says is there as soon as our list ran.)
    at_place!(WAIT, fn(usize, u64, u64) -> u64)(b, 0x1234, 9);
    assert_eq!(calls().iter().map(|c| c.0).collect::<Vec<_>>(), [WAIT]);
    let (window, at) = d.r.space.place(HIGH + 0x3008).unwrap();
    assert_ne!(d.gpu.read_buffer(window, at, 8), [0; 8]);
    // Place 3 of the persistent views is given back while the pool's next is 7: it is there again some frames later.
    let pool = d.m.take(0x40);
    put(pool + 0x30, 32usize);
    put(base + VIEW_POOL, [pool as u64, d.records as u64, 5 << 32 | 7]);
    at_place!(VIEW_GIVEN_BACK, fn(u64))(d.records as u64 + 3 * 32);
    let next = || unsafe { get::<u64>(base + VIEW_POOL + 16) };
    at_place!(FRAME_END, fn() -> u64)();
    assert_eq!(calls().iter().map(|c| c.0).collect::<Vec<_>>(), [FRAME_END]);
    assert_eq!(next(), 5 << 32 | 7);
    (0..5).for_each(|_| _ = at_place!(FRAME_END, fn() -> u64)());
    assert_eq!(calls().len(), 5);
    // SAFETY: a record of the test's.
    assert_eq!((next(), unsafe { get::<u32>(d.records + 3 * 32) }), (6 << 32 | 3, 7));
    // A buffer from its making to its end.
    const AT: usize = 0x9_8000_0000;
    // SAFETY: a plain reservation of our own.
    assert_eq!(unsafe { VirtualAlloc(Some(AT as *const _), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize, AT);
    let buffer = d.m.take(0x48);
    put(buffer + 8, [16u32, 4]);
    put(buffer + 0x18, AT);
    put(AT, 31u32);
    plain(CREATE, buffer, 0);
    // SAFETY: the card's memory behind the buffer.
    let on_card = |d: &Desk| unsafe { d.r.space.pointer(AT as u64).unwrap().cast::<u32>().read() };
    assert_eq!(on_card(&d), 31);
    put(AT, 32u32);
    let lock = d.m.take(0x40);
    put(lock, AT);
    put(lock + 0x10, 0x77usize);
    put(lock + 0x30, buffer);
    put(lock + 0x3c, 2u8);
    assert_eq!(at_place!(UNLOCK, fn(usize) -> u64)(lock), 0x101);
    assert_eq!((calls()[0].0, on_card(&d)), (UNLOCK, 32));
    plain(RELEASE, buffer, 0);
    // A buffer of constants the engine takes memory for: ours takes it, on 256 bytes, and the bytes are in it before the engine's function.
    let made = |bind: u16, init: usize| {
        put(buffer + 0xc, [48u16, bind]);
        put(buffer + 0x10, 0b1_0001u16);
        *ASKED.lock().unwrap() = [0; 4];
        assert_eq!(at_place!(CREATE, fn(usize, usize) -> u64)(buffer, init), 0x101);
        // SAFETY: the test's own object.
        let flags = unsafe { get::<u16>(buffer + 0x10) };
        (*ASKED.lock().unwrap(), calls()[0].1[1] as usize, *MADE_WITH.lock().unwrap(), flags)
    };
    let init = d.m.take(24);
    put(AT + 0x1000, 77u32);
    put(AT, 0u32);
    put(init, [AT + 0x1000, 4, 0]);
    GIVES.store(AT, Relaxed);
    let (asked, _, with, flags) = made(4, init);
    // SAFETY: the reservation above.
    assert_eq!((asked, with, flags, unsafe { get::<u32>(AT) }), ([2, 1, 48 * 16, 256], [0, 0, AT], 0b1_0101, 77));
    assert_eq!(made(4, 0).2, [0, 0, AT], "without bytes to put in");
    // No room, another kind of buffer, memory of the caller's: as the engine does it.
    GIVES.store(0, Relaxed);
    assert_eq!((made(4, init).1, made(4, init).3), (init, 0b1_0001));
    GIVES.store(AT, Relaxed);
    assert_eq!((made(2, init).0, made(2, init).1), ([0; 4], init));
    put(init, [0, 0, AT + 0x2000]);
    assert_eq!((made(4, init).0, made(4, init).1), ([0; 4], init));
    plain(RELEASE, buffer, 0);
    (0..10).for_each(|_| d.r.space.frame());
    assert!(!d.r.space.backed(AT as u64, 16));
    structures(&mut d, base, b);
    // Four things were refused, all on purpose; the card has nothing to complain of.
    let line = d.r.line();
    let refused = [
        "draw inside another command of its context",
        "no arena in the card's memory",
        "no memory behind a structure",
        "a structure of a file without its geometry",
    ];
    for why in refused {
        assert!(line.contains(&format!("(\"{why}\", 1)")), "{line}");
    }
    assert_eq!(line.rsplit_once('[').unwrap().1.matches("(\"").count(), refused.len(), "{line}");
    let said = d.gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// What the engine does with structures for rays, by its own calls.
fn structures(d: &mut Desk, base: usize, b: usize) {
    use super::super::super::rays::Inputs;
    let rays = &d.r.rays;
    let take = at_place!(STRUCTURE_MEMORY, fn(u64, u8) -> u64);
    let back = at_place!(STRUCTURE_MEMORY_BACK, fn(u64));
    // From the heap for everything: ours, and the engine's own function does not hear of it.
    let at = take(1000, 1);
    assert!(rays.holds(at) && rays.at(at).is_some_and(|(len, built)| len == 1000 && built.is_none()));
    back(at);
    assert_eq!((rays.at(at).is_none(), calls().len()), (true, 0));
    // Somebody else's goes on. A piece of the engine's stretch that is not in ours is given back to it.
    back(0x7777);
    assert_eq!(calls().iter().map(|c| (c.0, c.1[0])).collect::<Vec<_>>(), [(STRUCTURE_MEMORY_BACK, 0x7777)]);
    assert_eq!(take(300, 0), 0);
    assert_eq!(calls().iter().map(|c| (c.0, c.1[0])).collect::<Vec<_>>(), [(STRUCTURE_MEMORY, 300), (STRUCTURE_MEMORY_BACK, 0x101)]);
    at_place!(STRETCH, fn(u64))(5 << 20);
    assert_eq!(calls().iter().map(|c| (c.0, c.1[0])).collect::<Vec<_>>(), [(STRETCH, 5 << 20)]);

    // A geometry, a record of it, and its sizes through the import.
    d.write(HIGH + 0x900, &[0f32, 0.0, 5.0, 1.0, 0.0, 5.0, 0.0, 1.0, 5.0].map(f32::to_bits));
    let geometry = d.m.of([1u64 << 32, 0, 6 << 32, 3 << 32, 0, HIGH + 0x900, 12]);
    let record = d.m.take(0x40);
    put(record + 0x28, Inputs::new(1, 0x14, 1, geometry as u64));
    let rays = &d.r.rays;
    // SAFETY: the test's image, whose import is a function of these arguments now; a record of the test's.
    let sizes = unsafe {
        let mut sizes = [0u64; 3];
        let ask: extern "system" fn(usize, usize, usize, *mut [u64; 3]) = std::mem::transmute(get::<usize>(base + SIZES));
        ask(0x99, record + 0x28, 0, &mut sizes);
        assert_eq!(sizes, rays.sizes_of(record + 0x28));
        sizes
    };
    assert!(sizes[0] >= 256);

    // A file's: its entry gets memory of ours, which goes back with it.
    type Registers = extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> usize;
    // SAFETY: a function of the image with these arguments.
    let register: Registers = unsafe { std::mem::transmute(base + OF_FILE) };
    let entry = d.m.take(0x78);
    let rays = &d.r.rays;
    ENTRY.store(entry, Relaxed);
    let registered = |flags: u32, record: usize| {
        put(entry, flags);
        put(entry + 0x18, 0x1111u64);
        put(entry + 0x20, 0x2222u64);
        put(entry + 0x28, record);
        assert_eq!(register(1, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 21), entry);
        // SAFETY: the test's entry.
        unsafe { get::<[u64; 2]>(entry + 0x18) }
    };
    assert_eq!(registered(0, record), [0x1111, 0x2222], "one the engine builds itself");
    let [_, first] = registered(1 << 9, record);
    assert!(rays.at(first).is_some_and(|(len, _)| len == sizes[0]));
    // (The engine's entries change places from one frame to the next. Another one where this was says nothing about it.)
    let [_, second] = registered(1 << 9, record);
    assert!([first, second].iter().all(|at| rays.at(*at).is_some_and(|(len, _)| len == sizes[0])));
    let gone = d.m.take(0x60);
    let rays = &d.r.rays;
    put(gone, 1u32);
    put(gone + 0x10, second);
    put(gone + 0x30 + 0x10, 0x3333u64);
    put(base + LISTS_GONE + 32, 2u32);
    put(base + LISTS_GONE + 36, gone);
    at_place!(GONE, fn(u32))(2);
    // SAFETY: as above.
    assert_eq!(unsafe { (get::<u64>(gone + 0x10), get::<u64>(gone + 0x40)) }, (0, 0x3333));
    assert_eq!((rays.at(second), calls()[0].0), (None, GONE));
    assert!(rays.at(first).is_some());
    put(gone + 0x10, first);
    at_place!(GONE, fn(u32))(2);
    assert_eq!((rays.at(first), calls()[0].0), (None, GONE));
    assert_eq!(registered(1 << 9, 0), [0, 0], "without its geometry it is not there");

    // Built where it was to be unpacked; then its bytes are "copied" to be brought up to date from then on.
    let [_, at] = registered(1 << 9, record);
    let lists = [d.m.of(at), d.m.of(record), d.m.of(0u8), d.m.of(0x1111u64)];
    let rays = &d.r.rays;
    at_place!(UNPACK, fn(usize, usize, usize, usize, u32))(b, lists[3], lists[0], lists[1], 1);
    assert!(rays.at(at).is_some_and(|(_, built)| built.is_some()));
    let copies = at_place!(COPIES, fn(usize, usize, usize) -> usize);
    let own = take(sizes[0], 1);
    assert_eq!(copies(own as usize, at as usize, 1 << 20), own as usize);
    assert!(rays.at(at).is_none());
    let (from, to) = (d.m.of(0x1234_5678u64), d.m.take(8));
    let rays = &d.r.rays;
    assert_eq!(copies(to, from, 8), to);
    // SAFETY: as above.
    assert_eq!(unsafe { get::<u64>(to) }, 0x1234_5678);

    // Built by its record; a structure of instances begins the other half of their records.
    let build = at_place!(BUILD, fn(usize, usize, usize, usize, u32, u64, u64, u8));
    put(record, sizes);
    put(lists[0], own);
    build(b, lists[1], lists[0], lists[2], 1, 0, 0, 1);
    assert!(rays.at(own).is_some_and(|(_, built)| built.is_some()));
    put(base + TRANSIENT, [5u64, 6]);
    let top = d.m.take(0x40);
    put(top + 0x28, Inputs::new(0, 4, 0, 0));
    let room = take(65536, 1);
    let more = [d.m.of(top), d.m.of(room)];
    build(b, more[0], more[1], 0, 1, 0, 0, 0);
    // SAFETY: variables of the test's image.
    assert_eq!(unsafe { (get::<u32>(base + TRANSIENT_HALF), get::<[u64; 2]>(base + TRANSIENT)) }, (1, [5, 0]));
    build(b, more[0], more[1], 0, 1, 0, 0, 0);
    // SAFETY: as above.
    assert_eq!(unsafe { (get::<u32>(base + TRANSIENT_HALF), get::<[u64; 2]>(base + TRANSIENT)) }, (0, [0, 0]));
    let rays = &d.r.rays;
    assert!(rays.at(room).is_some_and(|(_, built)| built.is_some()));
    at_place!(MAKE_SMALL, fn(usize, usize, usize, u32))(b, 0, 0, 0);

    // Flags of an instance, as the engine's own function has them, without the one only the console knows.
    let flags = at_place!(FLAGS, fn(u32) -> u64);
    for of in 0..32u32 {
        let side = if of & 4 != 0 { 1 } else { of >> 2 & 2 };
        let solid = if of & 1 != 0 { 4 } else { of * 4 & 8 };
        assert_eq!(flags(of), u64::from(side | solid), "{of}");
    }
    assert_eq!(calls().len(), 0);
    assert_eq!(at_place!(SEGMENT_END, fn(usize) -> u64)(b), 0x101);
    calls();
}
