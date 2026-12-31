// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The objects as the engine uses them: by the places in their tables.
use std::sync::atomic::AtomicU64;

use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::super::mapper::Mapper;
use super::super::recorder::Lists;
use super::super::screen::Asked;
use super::super::testgpu::Gpu;
use super::super::textures::Textures;
use super::*;

/// Calls the method at `place` (in bytes) of an object's table.
macro_rules! call {
    ($object:expr, $place:literal $(, $arg:expr => $t:ty)*) => {{
        let object: usize = $object;
        // SAFETY: an object of ours, whose method has these arguments.
        #[allow(unused_unsafe)] // (some call it from such a block)
        unsafe {
            let method = $crate::title::get::<usize>($crate::title::get::<usize>(object) + $place);
            std::mem::transmute::<usize, extern "system" fn(usize $(, $t)*) -> u64>(method)(object $(, $arg)*)
        }
    }};
}
pub(in super::super) use call;

#[test]
fn the_engine_finds_its_way_through_the_tables() {
    let Some(gpu) = Gpu::get() else { return };
    let s = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Arc::new(Screen::new(&gpu.device, gpu.queue.clone(), textures, Box::new(Asked), |_| None, |_| Vec::new()).unwrap());
    let all = Objects::new(s.clone(), screen.clone(), 0);
    let graphics = all.queue(0).unwrap();
    let compute: Vec<usize> = (0..4).map(|_| all.queue(2).unwrap()).collect();
    assert!(all.queue(2).is_none() && all.queue(3).is_none(), "there are no more, and none for copies");
    // A picture nothing was ever drawn into (what is shown otherwise: `screen.rs`).
    let picture = 0x5678usize;
    let mut plane = [0u64; 9];
    plane[1] = 1;
    plane[2] = &raw const picture as u64;
    assert_eq!(call!(graphics, 0x100, 1 => u32, plane.as_ptr() => *const u64, 0 => usize) as i32, 0);
    assert!(screen.line().contains("nothing was drawn into its picture\": 1"), "{}", screen.line());
    let mut rate = 0u64;
    assert_eq!(call!(graphics, 0x90, &raw mut rate => *mut u64) as i32, 0);
    assert!(rate > 1_000_000, "{rate}");

    // A list: what the engine puts into it stands between ours.
    let memory = all.memory();
    assert_eq!(call!(memory, 0x48, 1 => usize, 2 => usize) as i32, 0);
    let list = all.list(0);
    // SAFETY: the list just made.
    let of = unsafe { List::at(list) }.unwrap();
    // SAFETY: other objects, and none.
    assert!(unsafe { List::at(graphics).is_none() && List::at(0).is_none() });
    let ours = |compute| {
        let o = s.open(compute).unwrap();
        // SAFETY: a fresh list of ours.
        unsafe { o.list.Close() }.unwrap();
        o
    };
    assert_eq!(call!(list, 0x458, memory => usize, 0 => usize, 0 => u32) as i32, 0);
    let word = AtomicU64::new(0);
    let at = word.as_ptr() as u64;
    s.send(ours(false), list);
    call!(list, 0x240, at => u64, 5 => u64, 0x800 => u32, 0 => u32);
    call!(list, 0x250, at => u64, 7 => u32, 5 => u64, 1 => u32);
    s.send(ours(false), list);
    call!(list, 0x3f8, 0x1234 => usize);
    assert_eq!(call!(list, 0x48) as i32, 0);
    let said = |o: &Order| match *o {
        Order::Run(_) => "run".to_owned(),
        Order::Late(_) => "late".to_owned(),
        Order::Wait { address, value } => format!("wait {} {value}", address == at),
        Order::Write { address, value } => format!("write {} {value}", address == at),
        Order::Note { value, .. } => format!("note {value}"),
    };
    assert_eq!(lock(&of.orders).iter().map(said).collect::<Vec<_>>(), ["run", "write true 5", "wait true 5", "run"]);
    // The room for packets the engine writes itself is none, whatever it does to the list.
    assert!(of.console.iter().all(|w| *w == 0) && std::mem::offset_of!(List, console) == 0x18);
    // SAFETY: as `list`.
    assert_eq!(unsafe { get::<u32>(list + 0x10) }, 0);
    assert_eq!(call!(list, 0x40), 0);

    // Its queue runs that, in the order it stands there; and the fence says when.
    let fence = fence(0);
    assert_eq!(call!(fence, 0x40), 0);
    // SAFETY: a plain creation.
    let event = unsafe { CreateEventW(None, false, false, None) }.unwrap();
    assert_eq!(call!(fence, 0x48, 9 => u64, event.0 as usize => usize) as i32, 0);
    let lists = [list, all.list(0)];
    call!(graphics, 0x118, 2 => u32, lists.as_ptr() => *const usize, 0 => u64, 3 => u32);
    assert!(lock(&of.orders).is_empty(), "the list is free for the next");
    assert_eq!(call!(graphics, 0x80, fence => usize, 9 => u64) as i32, 0);
    let began = std::time::Instant::now();
    while call!(fence, 0x40) < 9 {
        assert!(began.elapsed().as_secs() < 5);
        s.land();
    }
    // SAFETY: the event just made; the word the fence names.
    unsafe {
        assert_eq!(WaitForSingleObject(event, 1000), WAIT_OBJECT_0);
        assert_eq!(get::<u64>(call!(fence, 0x60) as usize), 9);
    }
    assert_eq!(word.load(Relaxed), 5);
    assert!(s.line().contains("2+0+0+0+0 run in 2+0+0+0+0 calls"), "{}", s.line());

    // One that begins anew has nothing of what was in it, and the last one to let go of it frees it with the rest.
    s.send(ours(false), list);
    call!(list, 0x458, memory => usize, 0 => usize, 0 => u32);
    assert!(lock(&of.orders).is_empty());
    s.send(ours(false), list);
    let held = Arc::strong_count(&s);
    let mut same = 0usize;
    assert_eq!(call!(list, 0x0, 0 => usize, &raw mut same => *mut usize) as i32, 0);
    assert_eq!((same, call!(list, 0x10) as u32, call!(list, 0x10) as u32), (list, 1, 0));
    assert_eq!(Arc::strong_count(&s), held - 1);
    assert!(s.line().contains("2 never ran because"), "{}", s.line());
    // What ours do not have is answered, not jumped into.
    assert_eq!(call!(compute[3], 0x88, 0 => usize, 0 => u64) as i32, NOT_THERE);
    assert_eq!(call!(lists[1], 0x60, 3 => u32) as i32, NOT_THERE);
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}
