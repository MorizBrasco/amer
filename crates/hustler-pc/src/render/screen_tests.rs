// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the window shows, read back from its buffers, for a window nobody sees.
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
use windows::core::w;

use super::super::testgpu::{Gpu, committed};
use super::*;

/// Keeps what the window shows of every frame.
#[derive(Clone, Default)]
struct Every(Arc<Mutex<Vec<Shot>>>);

impl Shots for Every {
    fn wants(&self, _: u64) -> bool {
        true
    }
    fn take(&self, _: u64, shot: Shot) {
        lock(&self.0).push(shot);
    }
}

thread_local! {
    /// The calling thread's next pictures for files get no memory.
    pub(super) static NO_MEMORY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Never;

impl Shots for Never {
    fn wants(&self, _: u64) -> bool {
        false
    }
    fn take(&self, _: u64, _: Shot) {
        unreachable!()
    }
}

fn hidden([width, height]: [u32; 2]) -> Option<usize> {
    // SAFETY: a plain creation, with a class of the system's.
    unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, width as i32, height as i32, None, None, None, None) }
        .ok()
        .map(|w| w.0 as usize)
}

/// A texture of the engine's object `object` with these texels of four bytes.
fn texture(gpu: &Gpu, all: &Textures, object: usize, [width, height]: [u32; 2], format: u32, texel: impl Fn(u32, u32) -> u32) -> Arc<Tex> {
    let tex = all.of(object, &[3, 0, 0, 0, width, 0, height, 1 | 1 << 16, format, 1, 0, 0, 5, 0]).unwrap();
    fill(gpu, &tex.resource, [width, height], format, texel);
    tex
}

fn fill(gpu: &Gpu, into: &ID3D12Resource, [width, height]: [u32; 2], format: u32, texel: impl Fn(u32, u32) -> u32) {
    const PITCH: u32 = 256;
    let from = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, u64::from(PITCH * height), D3D12_RESOURCE_FLAG_NONE);
    let place = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer nobody releases.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: kind,
        Anonymous: what,
    };
    // SAFETY: rows inside the buffer, a copy of all of them, run before the buffer goes.
    unsafe {
        let mut p = std::ptr::null_mut();
        from.Map(0, None, Some(&mut p)).unwrap();
        for y in 0..height {
            for x in 0..width {
                p.cast::<u8>().add((PITCH * y + 4 * x) as usize).cast::<u32>().write(texel(x, y));
            }
        }
        let rows = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(format as i32), Width: width, Height: height, Depth: 1, RowPitch: PITCH },
        };
        let to = place(into, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        let of = place(&from, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows });
        gpu.run(|l| l.CopyTextureRegion(&to, 0, 0, 0, &of, None));
    }
}

/// Panels over pictures of 16 x 8, new ones with every fourth picture; none over others. (Pixels are drawn four at a time: the first one's edges go
/// through such fours.)
fn panels(size: [u32; 2]) -> Vec<Arc<Pane>> {
    static ASKED: Mutex<(u32, Vec<Arc<Pane>>)> = Mutex::new((0, Vec::new()));
    if size != [16, 8] {
        return Vec::new();
    }
    let (n, now) = &mut *lock(&ASKED);
    if n.is_multiple_of(4) {
        *now = vec![Arc::new(panel([3, 1], [5, 3], *n)), Arc::new(panel([12, 6], [8, 8], *n))];
    }
    *n += 1;
    // (The first two pictures have none.)
    if *n > 2 { now.clone() } else { Vec::new() }
}

/// A panel whose texels cover nothing, half, all.
fn panel(at: [u32; 2], size: [u32; 2], n: u32) -> Pane {
    let texels = (0..size[0] * size[1]).map(|i| [0, 0x8020_4060, 0xff00_0000 | (n & 63) << 18 | i][i as usize % 3]).collect();
    Pane { at, size, texels }
}

fn plane(object: &usize, colours: u32) -> Plane {
    Plane { token: 0, count: 1, resources: object, part: [0; 2], colours, rest: [0; 7] }
}

fn at(s: &Shot, x: u32, y: u32) -> u32 {
    let i = s.pitch * y as usize + 4 * x as usize;
    u32::from_le_bytes(s.rows[i..i + 4].try_into().unwrap())
}

/// Colours eight bits each, red first.
fn eight(c: u32) -> [i32; 3] {
    [c & 255, c >> 8 & 255, c >> 16 & 255].map(|c| c as i32)
}

fn ten(c: u32) -> [i32; 3] {
    [c & 1023, c >> 10 & 1023, c >> 20 & 1023].map(|c| c as i32)
}

fn near(a: [i32; 3], b: [i32; 3], by: i32) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= by)
}

#[test]
fn the_window_shows_the_picture_and_the_interface_over_it() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let every = Every::default();
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(every.clone()), hidden, panels).unwrap();
    // (The present draws on the queue itself: what fills the textures has to be there first, as the engine's lists are.)
    let (scene, over, large, unknown) = (0x100usize, 0x200usize, 0x300usize, 0x400usize);
    let picture = |x: u32, y: u32| 0xff00_0000 | x * 15 | y * 30 << 8 | (x ^ y) * 9 << 16;
    // Nothing, half of a colour, all of one.
    let interface = |x: u32, _: u32| [0, 0x8000_4020, 0xff30_60c0, 0][x as usize % 4];
    let _held = [
        texture(&gpu, &textures, scene, [16, 8], 28, picture),
        texture(&gpu, &textures, over, [16, 8], 29, interface),
        texture(&gpu, &textures, large, [32, 24], 24, |x, y| 3 << 30 | x * 33 | y * 40 << 10 | 1023 << 20),
    ];
    // SAFETY: pictures of the test's, there for the calls.
    let show = |planes: &[Plane]| unsafe { screen.show(planes.len() as u32, planes.as_ptr()) };
    show(&[plane(&scene, 0), plane(&over, 0)]);
    show(&[plane(&scene, 0)]);
    show(&[plane(&large, 0)]);
    show(&[plane(&unknown, 0)]);
    show(&[]);
    let shots = lock(&every.0);
    let kinds: Vec<_> = shots.iter().map(|s| (s.size, s.format, s.white)).collect();
    let (eights, tens) = (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM);
    assert_eq!(kinds, [([16, 8], eights, 0.0), ([16, 8], eights, 0.0), ([32, 24], tens, 0.0)], "{}", screen.line());
    for (x, y) in (0..16).flat_map(|x| (0..8).map(move |y| (x, y))) {
        let (under, i) = (eight(picture(x, y)), interface(x, y));
        let left = 1.0 - f64::from(i >> 24) / 255.0;
        let mut want = under;
        want.iter_mut().zip(eight(i)).for_each(|(u, i)| *u = (f64::from(*u) * left).round() as i32 + i);
        assert!(near(eight(at(&shots[0], x, y)), want, 1), "{x} {y}: {:x?} for {want:x?}", at(&shots[0], x, y));
        assert_eq!(at(&shots[1], x, y), picture(x, y), "{x} {y}");
    }
    assert_eq!(ten(at(&shots[2], 31, 23)), [31 * 33, 23 * 40, 1023]);
    // As a picture of eight bits a colour.
    let rows = plain(&shots[2]).unwrap();
    let i = shots[2].pitch * 23 + 4 * 31;
    assert_eq!(rows[i..i + 4], [255, (23.0 * 40.0 / 1023.0 * 255.0f64).round() as u8, 255, 255]);
    drop(shots);
    // Panels of ours lie over both, texel for texel, each picture with its own; what goes beyond the picture is not seen.
    for _ in 0..12 {
        show(&[plane(&scene, 0), plane(&over, 0)]);
    }
    let shots = lock(&every.0);
    for (i, shot) in shots.iter().enumerate().skip(3) {
        // (That many pictures of this size came before: two, and those of this loop.)
        let n = (i as u32 - 1) / 4 * 4;
        for (x, y) in (0..16).flat_map(|x| (0..8).map(move |y| (x, y))) {
            let mut want = eight(at(&shots[0], x, y));
            for (from, size) in [([3, 1], [5, 3]), ([12, 6], [8, 8])] {
                let Some([px, py]) = x.checked_sub(from[0]).zip(y.checked_sub(from[1])).map(|(x, y)| [x, y]).filter(|p| p[0] < size[0] && p[1] < size[1]) else { continue };
                let t = panel(from, size, n).texels[(py * size[0] + px) as usize];
                let left = 1.0 - f64::from(t >> 24) / 255.0;
                let over = [t >> 16 & 255, t >> 8 & 255, t & 255].map(|c| c as i32);
                want.iter_mut().zip(over).for_each(|(w, o)| *w = (f64::from(*w) * left).round() as i32 + o);
            }
            assert!(near(eight(at(shot, x, y)), want, 1), "picture {i}, {x} {y}: {:x} for {want:x?}", at(shot, x, y));
        }
    }
    let sheets = lock(&screen.0).sheets.len();
    assert!(sheets <= 2 * IN_THE_AIR, "{sheets} sheets");
    let line = screen.line();
    assert!(line.contains("15 frames shown, 13 with something laid over") && line.contains("16x8 of format 28"), "{line}");
    assert!(line.contains("nothing was drawn into its picture\": 1"), "{line}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn presents_go_round_with_few_lists_and_let_go_of_what_they_showed() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let (first, second) = (0x100usize, 0x200usize);
    let one = texture(&gpu, &textures, first, [64, 32], 28, |x, y| x * y);
    let two = texture(&gpu, &textures, second, [64, 32], 28, |x, _| x);
    let before = (Arc::strong_count(&one), Arc::strong_count(&two));
    // SAFETY: as above.
    let show = |object: &usize| unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(object, 0)))) };
    show(&first);
    assert_eq!(Arc::strong_count(&one), before.0 + 1, "the list still reads it, as far as anybody knows");
    for _ in 0..4 * IN_THE_AIR {
        show(&second);
    }
    let s = &mut *lock(&screen.0);
    assert!(s.air.all.len() <= IN_THE_AIR && s.shown == 4 * IN_THE_AIR as u64 + 1, "{} lists, {:?}", s.air.all.len(), s.whys);
    s.air.settle(&s.queue).unwrap();
    assert!(Arc::strong_count(&two) <= before.1 + IN_THE_AIR);
    assert_eq!(Arc::strong_count(&one), before.0, "its list ran, and was used again");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A present that fails after its list was opened, or as that closes, costs one picture: those after it are shown.
#[test]
fn a_present_that_failed_half_way_is_not_the_last() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let object = 0x100usize;
    let _held = texture(&gpu, &textures, object, [64, 32], 28, |x, y| x * y);
    let present = plane(&object, 0);
    // SAFETY: a picture of the test's, there for the calls.
    let show = || unsafe { screen.show(1, &raw const present) };
    show();
    for n in 0..2 * IN_THE_AIR {
        {
            // What was there when it failed: an open list nobody sent.
            let s = &mut *lock(&screen.0);
            s.air.open(&gpu.device).unwrap_or_else(|why| panic!("after {n}: {why}"));
        }
        show();
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
    // (Longer than all lists: nobody may wait for a present the card never got.)
    for n in 0..2 * IN_THE_AIR {
        let s = &mut *lock(&screen.0);
        let i = s.air.open(&gpu.device).unwrap_or_else(|why| panic!("after {n}: {why}"));
        // SAFETY: an open list. (It closes only once.)
        unsafe { s.air.all[i].list.Close() }.unwrap();
        assert!(s.air.fly(i, &s.queue).is_err());
    }
    show();
    let s = lock(&screen.0);
    assert_eq!(s.shown, 2 * IN_THE_AIR as u64 + 2, "{:?}", s.whys);
}

/// A frame that a picture for a file is wanted of is shown, whether there is memory for that or not.
#[test]
fn a_picture_for_a_file_that_fails_does_not_cost_the_frame() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let every = Every::default();
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(every.clone()), hidden, |_| Vec::new()).unwrap();
    let object = 0x100usize;
    let _held = texture(&gpu, &textures, object, [64, 32], 28, |x, y| x * y);
    let present = plane(&object, 0);
    for none in [false, true, true, false] {
        NO_MEMORY.set(none);
        // SAFETY: a picture of the test's, there for the calls.
        unsafe { screen.show(1, &raw const present) };
    }
    {
        let mut s = lock(&screen.0);
        assert_eq!((s.shown, lock(&every.0).len()), (4, 2), "{:?}", s.whys);
        assert_eq!(s.whys.values().sum::<u64>(), 2, "{:?}", s.whys);
        // The same with pictures between the engine's.
        let from = vec![texture(&gpu, &textures, 0x1000, [64, 32], 28, |x, _| x)];
        s.between = Box::new(Makes { each: || 1, from, asked: Arc::default() });
    }
    for none in [false, true, true, false] {
        NO_MEMORY.set(none);
        // SAFETY: as above.
        unsafe { screen.show(1, &raw const present) };
        NO_MEMORY.set(false);
    }
    shown(&screen);
    let s = lock(&screen.0);
    assert_eq!((s.shown, lock(&every.0).len()), (8, 4), "{:?}", s.whys);
    assert_eq!(s.whys.values().sum::<u64>(), 4, "{:?}", s.whys);
}

/// Buffers that could not be had in another size are asked for again.
#[test]
fn a_window_that_could_not_change_its_size_tries_again() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let (small, large) = (0x100usize, 0x200usize);
    let _held = [texture(&gpu, &textures, small, [16, 8], 28, |x, _| x), texture(&gpu, &textures, large, [32, 24], 28, |x, _| x)];
    // SAFETY: as above.
    let show = |object: &usize| unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(object, 0)))) };
    show(&small);
    // (DXGI gives no others while somebody has one of these.)
    let kept = lock(&screen.0).chain.as_ref().map(|c| c.targets[0].0.clone());
    show(&large);
    if lock(&screen.0).shown != 1 {
        show(&small);
        assert_eq!(lock(&screen.0).shown, 1);
    }
    drop(kept);
    show(&small);
    show(&large);
    // (Without buffers, and nobody knows how large they are to be just now: the picture's size, then.)
    {
        let s = &mut *lock(&screen.0);
        s.air.settle(&s.queue).unwrap();
        let chain = s.chain.as_mut().unwrap();
        chain.targets.clear();
        (chain.size, s.output) = ([0; 2], || Output::Given([0; 2]));
        s.shown -= 1;
    }
    show(&large);
    let s = lock(&screen.0);
    let chain = s.chain.as_ref().unwrap();
    assert_eq!((s.shown, chain.size, chain.targets.len()), (if s.whys.is_empty() { 4 } else { 3 }, [32, 24], BUFFERS as usize), "{:?}", s.whys);
}

/// Makes pictures of the test's textures, and notes what it was asked: the size, whether the one before was there, how many.
struct Makes {
    each: fn() -> usize,
    from: Vec<Arc<Tex>>,
    asked: Arc<Mutex<Vec<([u32; 2], bool, usize)>>>,
}

impl Between for Makes {
    fn each(&mut self) -> usize {
        (self.each)()
    }

    unsafe fn make(&mut self, list: &ID3D12GraphicsCommandList7, newest: &Newest, into: &[ID3D12Resource]) -> Result<bool, String> {
        lock(&self.asked).push((newest.size, newest.follows, into.len()));
        if newest.size == [32, 24] {
            return Err("too large".into());
        }
        // SAFETY: the caller's; the test's textures outlive the screen.
        into.iter().zip(&self.from).for_each(|(to, from)| unsafe { list.CopyResource(to, &from.resource) });
        Ok(newest.size == [16, 8])
    }
}

/// The finished pictures of the frame that came last, whether they were shown or not.
fn finished(gpu: &Gpu, screen: &Screen, pictures: usize) -> Vec<Shot> {
    let s = lock(&screen.0);
    let apart = s.apart.as_ref().unwrap();
    let kept = apart.kept.as_ref().unwrap();
    let of = &kept.frames[(apart.frames - 1) as usize % between::FRAMES];
    let shot = |(texture, _): &between::Target| {
        let mut read = None;
        // SAFETY: a texture at home.
        gpu.run(|l| read = Some(unsafe { read_back(&gpu.device, l, texture) }.unwrap()));
        let (bytes, at) = read.unwrap();
        Shot { size: kept.of.window, format: kept.of.window_format, pitch: at.RowPitch as usize, rows: mapped(&bytes).unwrap(), white: 0.0 }
    };
    of[..pictures].iter().map(shot).collect()
}

/// Until nothing waits any more.
fn shown(screen: &Screen) {
    let until = Instant::now() + std::time::Duration::from_secs(60);
    while lock(&screen.0).first().is_some() {
        assert!(Instant::now() < until, "a frame still waits after a minute");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn pictures_between_the_engines_have_the_same_over_them_and_are_shown_one_after_the_other() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let every = Every::default();
    let lies = |_: [u32; 2]| vec![Arc::new(panel([3, 1], [5, 3], 0))];
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(every.clone()), hidden, lies).unwrap();
    let (scene, over, large) = (0x100usize, 0x200usize, 0x300usize);
    let picture = |x: u32, y: u32| 0xff00_0000 | x * 15 | y * 30 << 8 | (x ^ y) * 9 << 16;
    let interface = |x: u32, _: u32| [0, 0x8000_4020, 0xff30_60c0, 0][x as usize % 4];
    let made = [|x: u32, _: u32| 0xff10_0000 | x * 9, |_: u32, y: u32| 0xff00_2000 | y * 21];
    let _held = [
        texture(&gpu, &textures, scene, [16, 8], 28, picture),
        texture(&gpu, &textures, over, [16, 8], 29, interface),
        texture(&gpu, &textures, large, [32, 24], 28, picture),
    ];
    let from: Vec<_> = made.iter().enumerate().map(|(i, t)| texture(&gpu, &textures, 0x1000 + 0x100 * i, [16, 8], 28, t)).collect();
    let asked = Arc::new(Mutex::new(Vec::new()));
    // SAFETY: pictures of the test's, there for the calls.
    let show = |planes: &[Plane]| unsafe { screen.show(planes.len() as u32, planes.as_ptr()) };
    let both = [plane(&scene, 0), plane(&over, 0)];
    // As the present has them without anything between.
    show(&both);
    lock(&screen.0).between = Box::new(Makes { each: || 2, from, asked: asked.clone() });
    show(&both);
    shown(&screen);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let began = Instant::now();
    show(&both);
    let of = finished(&gpu, &screen, 3);
    shown(&screen);
    let texels = [&made[0] as &dyn Fn(u32, u32) -> u32, &made[1], &picture];
    for (k, t) in texels.iter().enumerate() {
        for (x, y) in (0..16).flat_map(|x| (0..8).map(move |y| (x, y))) {
            let cover = |under: [i32; 3], c: u32, red_first: bool| {
                let colours = if red_first { eight(c) } else { [c >> 16 & 255, c >> 8 & 255, c & 255].map(|c| c as i32) };
                let left = 1.0 - f64::from(c >> 24) / 255.0;
                [0, 1, 2].map(|i| (f64::from(under[i]) * left).round() as i32 + colours[i])
            };
            let mut want = cover(eight(t(x, y)), interface(x, y), true);
            if (3..8).contains(&x) && (1..4).contains(&y) {
                want = cover(want, panel([3, 1], [5, 3], 0).texels[((y - 1) * 5 + x - 3) as usize], false);
            }
            assert!(near(eight(at(&of[k], x, y)), want, 1), "picture {k}, {x} {y}: {:x} for {want:x?}", at(&of[k], x, y));
        }
    }
    {
        // A picture for a file is the engine's own, and the same as ever.
        let shots = lock(&every.0);
        assert_eq!(shots.len(), 3);
        assert!(shots.iter().all(|s| s.rows == shots[0].rows) && of[2].rows == shots[0].rows);
        let s = lock(&screen.0);
        let order: Vec<_> = s.order.iter().map(|&(n, k, _)| (n, k)).collect();
        assert_eq!(order, [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)]);
        // The second frame took 30 ms or more: its pictures are 10 ms apart, or more.
        let after = [4, 5].map(|i| s.order[i].2 - began);
        assert!(after[0].as_millis() >= 10 && after[1].as_millis() >= 20, "{after:?}");
        assert_eq!((s.shown, s.covered), (3, 3));
    }
    // One whose maker fails is shown alone, and so is one it does not want.
    show(&[plane(&large, 0)]);
    shown(&screen);
    assert_eq!(lock(&screen.0).order.iter().rev().map(|o| (o.0, o.1)).take(2).collect::<Vec<_>>(), [(2, 0), (1, 2)], "alone");
    show(&both);
    let line = {
        shown(&screen);
        screen.line()
    };
    assert_eq!(*lock(&asked), [([16, 8], false, 2), ([16, 8], true, 2), ([32, 24], false, 2), ([16, 8], false, 2)]);
    assert!(line.contains("5 frames shown") && line.contains("between the engine's: too large\": 1"), "{line}");
    assert!(line.contains("; 2 between two of the engine's, ") && line.contains(" ms apart"), "{line}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// How many are wanted, the sizes, and whether there are any at all change while it runs. Each of the engine's pictures is shown, once, in its turn.
#[test]
fn pictures_between_the_engines_come_and_go_and_the_engines_are_all_shown() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static EACH: AtomicUsize = AtomicUsize::new(0);
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let (small, other) = (0x100usize, 0x200usize);
    let _held = [texture(&gpu, &textures, small, [16, 8], 28, |x, y| x * y), texture(&gpu, &textures, other, [24, 16], 28, |x, _| x)];
    let from = (0..3).map(|i| texture(&gpu, &textures, 0x1000 + 0x100 * i, [16, 8], 28, |x, _| x)).collect();
    lock(&screen.0).between = Box::new(Makes { each: || EACH.load(Relaxed), from, asked: Arc::default() });
    // SAFETY: as above.
    let show = |object: &usize| unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(object, 0)))) };
    let mut frames = 0;
    // (More than there may be are as many as there may be.)
    for (each, object) in [(0, &small), (1, &small), (3, &small), (0, &small), (9, &small), (2, &other), (2, &small), (0, &other)] {
        // Whoever has the chain's buffers keeps the window from getting others.
        let before = lock(&screen.0).chain.as_ref().map(|c| c.swap.clone());
        let turned = (EACH.swap(each, Relaxed) == 0) != (each == 0);
        for n in 0..12 {
            show(object);
            frames += 1;
            let s = lock(&screen.0);
            let waiting = s.apart.as_ref().map_or(0, |a| a.waiting.len());
            assert!(n > 0 || waiting < 2, "{waiting} frames wait, and their pictures are gone");
        }
        let s = lock(&screen.0);
        assert_eq!(s.apart.as_ref().map_or(0, |a| a.kept.as_ref().unwrap().of.each), each.min(between::MOST));
        if let (true, Some(before)) = (turned, before) {
            // SAFETY: a reference more, and that one less again.
            let left = unsafe {
                (before.vtable().base__.base__.base__.base__.base__.base__.AddRef)(before.as_raw());
                (before.vtable().base__.base__.base__.base__.base__.base__.Release)(before.as_raw())
            };
            assert_eq!(left, 1, "somebody still has the buffers of before");
        }
    }
    shown(&screen);
    let s = lock(&screen.0);
    assert_eq!((s.shown, &s.whys), (frames, &BTreeMap::new()));
    // Of each stretch with pictures between: every frame's last, and what comes before it of the same frame.
    let mut next = 0;
    let mut before = 0;
    for &(number, k, _) in &s.order {
        if (number, k) == (0, 0) || number == 0 && before != 0 {
            next = 0;
        }
        assert!(number == next || number == next + 1, "frame {number} after {before}: {:?}", s.order.iter().map(|o| (o.0, o.1)).collect::<Vec<_>>());
        (next, before) = (number, number);
    }
    drop(s);
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A card that is behind: the engine waits when three frames do, and goes on when there is room; no picture between is shown late.
#[test]
fn the_engine_waits_when_three_frames_wait_to_be_shown() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let object = 0x100usize;
    let _held = texture(&gpu, &textures, object, [16, 8], 28, |x, y| x * y);
    let from = vec![texture(&gpu, &textures, 0x1000, [16, 8], 28, |x, _| x)];
    lock(&screen.0).between = Box::new(Makes { each: || 1, from, asked: Arc::default() });
    // SAFETY: as above.
    let show = || unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(&object, 0)))) };
    show();
    shown(&screen);
    // SAFETY: a fence of the test's; the queue goes on when it says so.
    let gate: ID3D12Fence = unsafe {
        let gate = gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        gpu.queue.Wait(&gate, 1).unwrap();
        gate
    };
    let calls = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..between::FRAMES + 2 {
                show();
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        let s = lock(&screen.0);
        let (done, waiting) = (calls.load(std::sync::atomic::Ordering::SeqCst), s.apart.as_ref().unwrap().waiting.len());
        // SAFETY: as above.
        unsafe { gate.Signal(1) }.unwrap();
        // (The card has made all three before anybody can show the first.)
        s.air.wait(s.air.n).unwrap();
        drop(s);
        assert_eq!((done, waiting), (between::FRAMES, between::FRAMES));
    });
    shown(&screen);
    let s = lock(&screen.0);
    let apart = s.apart.as_ref().unwrap();
    assert_eq!((s.shown, apart.shown + apart.let_go), (between::FRAMES as u64 + 3, between::FRAMES as u64 + 3), "{:?}", s.whys);
    let first: Vec<_> = s.order.iter().map(|o| (o.0, o.1)).filter(|o| (1..between::FRAMES as u64).contains(&o.0)).collect();
    assert_eq!(first, [(1, 1), (2, 1)], "there was no time for what lies between them");
}

/// Between two pictures of a frame all of it goes and begins anew: the thread does not take the new first frame for the one it was at.
#[test]
fn a_frame_is_not_taken_for_one_of_another_beginning() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static EACH: AtomicUsize = AtomicUsize::new(1);
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let object = 0x100usize;
    let _held = texture(&gpu, &textures, object, [16, 8], 28, |x, y| x * y);
    let from = vec![texture(&gpu, &textures, 0x1000, [16, 8], 28, |x, _| x)];
    lock(&screen.0).between = Box::new(Makes { each: || EACH.load(Relaxed), from, asked: Arc::default() });
    let show = |each| {
        EACH.store(each, Relaxed);
        // SAFETY: as above.
        unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(&object, 0)))) };
    };
    let order = || lock(&screen.0).order.iter().map(|o| (o.0, o.1)).collect::<Vec<_>>();
    show(1);
    shown(&screen);
    show(0);
    std::thread::sleep(std::time::Duration::from_millis(200));
    // (Frames take long: there is much time between its two pictures.)
    show(1);
    while order().len() < 3 {
        std::thread::yield_now();
    }
    show(0);
    show(1);
    shown(&screen);
    assert_eq!(order(), [(0, 0), (0, 1)].repeat(3));
}

/// The screen ends while pictures wait: its thread ends with it, and nothing hangs.
#[test]
fn a_screen_that_ends_does_not_wait_for_what_waits() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let object = 0x100usize;
    let held = texture(&gpu, &textures, object, [16, 8], 28, |x, y| x * y);
    let before = Arc::strong_count(&held);
    for frames in 0..4 {
        let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
        lock(&screen.0).between = Box::new(between::tests::again(3));
        let state = Arc::downgrade(&screen.0);
        for _ in 0..frames {
            // SAFETY: as above.
            unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(&object, 0)))) };
        }
        drop(screen);
        assert!(state.upgrade().is_none() && Arc::strong_count(&held) == before, "after {frames} frames somebody still has it");
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// What `t` is at a pixel's middle when it is made larger or smaller, `step` of its texels to a pixel; worked out here by another way than the
/// program's: along the rows first, then along the columns.
fn resized(t: impl Fn(i64, i64) -> [f64; 3], [width, height]: [u32; 2], pixel: [u32; 2], step: [f64; 2]) -> [f64; 3] {
    let last = [i64::from(width) - 1, i64::from(height) - 1];
    let texel = |x: i64, y: i64| t(x.clamp(0, last[0]), y.clamp(0, last[1]));
    let middle = [0, 1].map(|i| (f64::from(pixel[i]) + 0.5) * step[i]);
    // Which texels count along one direction, and how much each.
    let counted = |i: usize| -> Vec<(i64, f64)> {
        if step[i] > 1.0 {
            let (from, to) = (middle[i] - step[i] / 2.0, middle[i] + step[i] / 2.0);
            let all = from.floor() as i64..to.ceil() as i64;
            return all.map(|n| (n, (to.min(n as f64 + 1.0) - from.max(n as f64)) / step[i])).collect();
        }
        (-1..=2)
            .map(|n| {
                let first = (middle[i] - 0.5).floor();
                let d = (first + n as f64 + 0.5 - middle[i]).abs();
                let part = if d < 1.0 { 1.5 * d.powi(3) - 2.5 * d.powi(2) + 1.0 } else { -0.5 * d.powi(3) + 2.5 * d.powi(2) - 4.0 * d + 2.0 };
                (first as i64 + n, part)
            })
            .collect()
    };
    let (across, down) = (counted(0), counted(1));
    std::array::from_fn(|c| {
        let sum: f64 = down.iter().map(|&(y, much)| much * across.iter().map(|&(x, much)| much * texel(x, y)[c]).sum::<f64>()).sum();
        if step.iter().any(|&s| s > 1.0) {
            return sum;
        }
        let near = [(1, 1), (2, 1), (1, 2), (2, 2)].map(|(x, y)| texel(across[x].0, down[y].0)[c]);
        sum.clamp(near.into_iter().fold(f64::MAX, f64::min), near.into_iter().fold(f64::MIN, f64::max))
    })
}

/// Buffers as large as the window: the picture is made as large as there is room for, the interface over it as well, and beside both is black.
#[test]
fn a_picture_is_made_as_large_as_the_window_and_keeps_its_shape() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let every = Every::default();
    let window = |_: [u32; 2]| hidden([40, 24]);
    let lies = |size: [u32; 2]| if size == [40, 24] { vec![Arc::new(panel([1, 1], [2, 2], 0))] } else { Vec::new() };
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(every.clone()), window, lies).unwrap();
    let (small, large, over, exact) = (0x100usize, 0x200usize, 0x300usize, 0x400usize);
    // Edges and slopes, each colour its own.
    let texel = |x: u32, y: u32| 0xff00_0000 | (x * 37 + y * 11) % 256 | (x * 15).min(255) << 8 | (if (x / 3 + y / 2) % 2 == 0 { 230 } else { 20 }) << 16;
    // (As the engine's: no colour is stronger than it covers.)
    let laid = |x: u32, y: u32| [0, 0x8000_4020, 0xff30_60c0, 0x4010_2030][((x / 2 + y / 3) % 4) as usize];
    let _held = [
        texture(&gpu, &textures, small, [16, 8], 28, texel),
        texture(&gpu, &textures, large, [60, 30], 28, texel),
        texture(&gpu, &textures, over, [64, 32], 28, laid),
        texture(&gpu, &textures, exact, [40, 20], 28, laid),
    ];
    // SAFETY: pictures of the test's, there for the calls.
    let show = |planes: &[Plane]| unsafe { screen.show(planes.len() as u32, planes.as_ptr()) };
    let wants = |output: fn() -> Output| lock(&screen.0).output = output;
    // As it always was, then in the window's size, with an interface that is larger, and with one of just that size; then a larger picture; another size
    // while it runs; and back.
    wants(|| Output::Picture);
    show(&[plane(&small, 0)]);
    wants(|| Output::Screen);
    show(&[plane(&small, 0)]);
    show(&[plane(&small, 0), plane(&over, 0)]);
    show(&[plane(&small, 0), plane(&exact, 0)]);
    // (Its panel is closed: this buffer had it, on the black above the picture.)
    lock(&screen.0).over = |_| Vec::new();
    show(&[plane(&large, 0)]);
    wants(|| Output::Given([32, 16]));
    show(&[plane(&small, 0)]);
    wants(|| Output::Picture);
    show(&[plane(&small, 0)]);
    let shots = lock(&every.0);
    let sizes: Vec<_> = shots.iter().map(|s| s.size).collect();
    assert_eq!(sizes, [[16, 8], [40, 24], [40, 24], [40, 24], [40, 24], [32, 16], [16, 8]], "{}", screen.line());
    let colours = |t: &dyn Fn(u32, u32) -> u32, x: i64, y: i64| eight(t(x as u32, y as u32)).map(f64::from);
    let parts = |t: &dyn Fn(u32, u32) -> u32, x: i64, y: i64| [f64::from(t(x as u32, y as u32) >> 24); 3];
    // (Shot, size of the picture, of the interface.)
    type Texels<'a> = &'a dyn Fn(u32, u32) -> u32;
    let of: [(usize, [u32; 2], Option<([u32; 2], Texels)>); 5] =
        [(1, [16, 8], None), (2, [16, 8], Some(([64, 32], &laid))), (3, [16, 8], Some(([40, 20], &laid))), (4, [60, 30], None), (5, [16, 8], None)];
    for (n, has, over) in of {
        let shot = &shots[n];
        // 40x24 has room for 40x20.
        let (top, shown) = if n == 5 { (0, [32, 16]) } else { (2, [40, 20]) };
        for (x, y) in (0..shot.size[0]).flat_map(|x| (0..shot.size[1]).map(move |y| (x, y))) {
            if (1..3).contains(&x) && (1..3).contains(&y) && n < 4 {
                // (The panel, in the window's corner and not in the picture's.)
                continue;
            }
            let is = eight(at(shot, x, y));
            if y < top || y >= top + shown[1] {
                assert_eq!(is, [0; 3], "shot {n}, {x} {y}: beside the picture");
                continue;
            }
            let pixel = [x, y - top];
            let step = |has: [u32; 2]| [0, 1].map(|i| f64::from(has[i]) / f64::from(shown[i]));
            let mut want = resized(|x, y| colours(&texel, x, y), has, pixel, step(has));
            if let Some((has, t)) = over {
                let colour = resized(|x, y| colours(t, x, y), has, pixel, step(has));
                let covers = resized(|x, y| parts(t, x, y), has, pixel, step(has));
                want = std::array::from_fn(|c| want[c] * (1.0 - covers[c] / 255.0) + colour[c]);
            }
            assert!(near(is, want.map(|w| w.round() as i32), 1), "shot {n}, {x} {y}: {is:?} for {want:?}");
        }
    }
    // The panel, in the window's corner: half of a colour above the picture, on black, and all of one on it.
    for shot in &shots[1..4] {
        assert_eq!([(1, 1), (2, 1), (1, 2)].map(|(x, y)| eight(at(shot, x, y))), [[0; 3], [0x20, 0x40, 0x60], [0, 0, 2]]);
    }
    for (x, y) in (0..16).flat_map(|x| (0..8).map(move |y| (x, y))) {
        assert!([0, 6].iter().all(|&n| at(&shots[n], x, y) == texel(x, y)), "{x} {y}: texel for texel, before and after");
    }
    drop(shots);
    let line = screen.line();
    assert!(line.contains("7 frames shown") && line.contains("not shown: {}"), "{line}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The thread a window belongs to may be busy, or wait for the one that presents: another size must not wait for it.
#[test]
fn buffers_of_another_size_do_not_wait_for_the_windows_thread() {
    if Gpu::get().is_none() {
        return;
    }
    static ITS: Mutex<Option<usize>> = Mutex::new(None);
    let (end, ends) = std::sync::mpsc::channel::<()>();
    let (say, made) = std::sync::mpsc::channel();
    let owner = std::thread::spawn(move || {
        say.send(hidden([48, 32])).unwrap();
        // (It has a window and never asks for messages.)
        let _ = ends.recv();
    });
    *lock(&ITS) = made.recv().unwrap();
    let (say, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let gpu = Gpu::get().unwrap();
        let textures = Arc::new(Textures::new(&gpu.device).unwrap());
        let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), |_| *lock(&ITS), |_| Vec::new()).unwrap();
        let object = 0x100usize;
        let _picture = texture(&gpu, &textures, object, [16, 8], 28, |x, y| x * y);
        for n in 0..12 {
            lock(&screen.0).output = [|| Output::Picture, || Output::Screen, || Output::Given([64, 40])][n % 3];
            // SAFETY: a picture of the test's, there for the call.
            unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(&object, 0)))) };
        }
        say.send(screen.line()).unwrap();
    });
    let line = done.recv_timeout(std::time::Duration::from_secs(60)).expect("it still waits after a minute");
    assert!(line.contains("12 frames shown") && line.contains("not shown: {}"), "{line}");
    drop(end);
    owner.join().unwrap();
}

/// On a screen in HDR: the engine's picture is made for it, the interface is not.
#[test]
fn an_interface_for_an_ordinary_screen_is_brought_to_a_bright_one() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 4];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
    let textures = Textures::new(&gpu.device).unwrap();
    let scene = |x: u32, y: u32| 3 << 30 | x * 60 | y * 200 << 10 | 700 << 20;
    // White, grey, colours; one that covers half of what is under it, one that is not there.
    let colours = [0xffff_ffffu32, 0xff80_8080, 0xff10_90e0, 0xffff_0000, 0x8040_2010, 0];
    let under = texture(&gpu, &textures, 0x100, SIZE, 24, scene);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |x, _| *colours.get(x as usize).unwrap_or(&0));
    let mut pass = Pass::new(&gpu.device).unwrap();
    // SAFETY: a target of the test's with its view; lists run before anything goes.
    let mut drawn = |white: f32, under: &Tex, bright: bool, over: Option<&Tex>| unsafe {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: SIZE[0].into(),
            Height: SIZE[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let device: ID3D12Device10 = gpu.device.cast().unwrap();
        let mut target: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        device
            .CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_RENDER_TARGET, None, None, None, &mut target)
            .unwrap();
        let target = target.unwrap();
        let views = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
        let views: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&views).unwrap();
        let view = views.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&target, None, view);
        let mut read = None;
        gpu.run(|l| {
            let part = |t: &'static ID3D12Resource, format: u32, bright| Part { texture: t, format: DXGI_FORMAT(format as i32), bright };
            // (They outlive the call.)
            let lent = |t: &Tex| std::mem::transmute::<&ID3D12Resource, &'static ID3D12Resource>(&t.resource);
            let laid = Laid { under: part(lent(under), under.format, bright), over: over.map(|o| part(lent(o), o.format, false)), white, place: output::place(SIZE, SIZE), scaled: false };
            pass.draw(&gpu.device, l, 0, view, SIZE, FORMAT, &laid).unwrap();
            barrier(l, &target, Use::Target, Use::CopiedFrom);
            read = Some(read_back(&gpu.device, l, &target).unwrap());
        });
        let (bytes, rows) = read.unwrap();
        Shot { size: SIZE, format: FORMAT, pitch: rows.RowPitch as usize, rows: mapped(&bytes).unwrap(), white }
    };
    // 100 nits are 0.50808 of the scale, in every colour.
    let shot = drawn(100.0, &under, true, Some(&over));
    assert_eq!(ten(at(&shot, 0, 0)), [520; 3], "white");
    // Seen as an ordinary screen shows it, the interface has its own colours again, and the picture is as it was where nothing covers it.
    let seen = plain(&shot).unwrap();
    for (x, c) in colours.iter().enumerate().take(4) {
        let there = u32::from_le_bytes(seen[4 * x..4 * x + 4].try_into().unwrap());
        assert!(near(eight(there), eight(*c), 2), "{x}: {there:x} for {c:x}");
    }
    for y in 0..4 {
        assert_eq!(at(&shot, 5, y) & 0x3fff_ffff, scene(5, y) & 0x3fff_ffff);
        assert_eq!(at(&shot, 15, y) & 0x3fff_ffff, scene(15, y) & 0x3fff_ffff);
    }
    // Half a colour over half of what is under it: what it would be alone, as much of it as covers.
    let nits = |c: f64| {
        let p = (c / 10000.0).powf(0.1593017578125);
        ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
    };
    let covers = 128.0 / 255.0;
    let l = [0x10, 0x20, 0x40].map(|c| (f64::from(c) / 128.0).powf(2.2));
    let wide = [[0.6274039, 0.3292830, 0.0433131], [0.0690973, 0.9195404, 0.0113623], [0.0163914, 0.0880133, 0.8955953]]
        .map(|m| m.iter().zip(l).map(|(m, l)| m * l).sum::<f64>());
    let under_it = ten(scene(4, 2));
    let want: [i32; 3] =
        std::array::from_fn(|i| (nits(wide[i] * 100.0) * covers * 1023.0 + f64::from(under_it[i]) * (1.0 - covers)).round() as i32);
    assert!(near(ten(at(&shot, 4, 2)), want, 2), "{:?} for {want:?}", ten(at(&shot, 4, 2)));
    // A picture that is not made for such a screen (its menus while it starts) is brought there as well.
    let shot = drawn(100.0, &over, false, None);
    assert_eq!(ten(at(&shot, 0, 0)), [520; 3]);
    // And on an ordinary screen nothing is done to anything.
    let shot = drawn(0.0, &under, false, None);
    assert_eq!(at(&shot, 7, 3), scene(7, 3));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn a_picture_that_waits_for_the_screen_never_goes_past_it() {
    let tears = DXGI_PRESENT_ALLOW_TEARING;
    assert_eq!([(0, true), (0, false)].map(|(n, past)| presented(n, past)), [(0, tears), (0, DXGI_PRESENT(0))]);
    // (Windows refuses a present that waits and may tear.)
    assert!((1..=4).all(|n| [true, false].iter().all(|&past| presented(n, past) == (n, DXGI_PRESENT(0)))));
}

#[test]
fn optical_grade_dewashes_scene_and_leaves_hud_untouched() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 8];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    let textures = Textures::new(&gpu.device).unwrap();
    // Measured GTA 6 washed-out green-gray shadow floor RGB (10, 11, 10) on left half, midtone (128, 128, 128) on right half.
    let scene = |x: u32, _: u32| if x < 8 { 0xff0a_0b0a } else { 0xff80_8080 };
    // Opaque HUD strip on x == 12..16, transparent elsewhere.
    let hud_pixel = 0xffc0_6030u32; // R=0x30, G=0x60, B=0xC0, A=0xFF
    let over = |x: u32, _: u32| if x >= 12 { hud_pixel } else { 0 };
    let under_tex = texture(&gpu, &textures, 0x9100, SIZE, 28, scene);
    let over_tex = texture(&gpu, &textures, 0x9200, SIZE, 28, over);
    let mut pass = Pass::new(&gpu.device).unwrap();
    let mut render = |g: grade::Params| unsafe {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: SIZE[0].into(),
            Height: SIZE[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let device: ID3D12Device10 = gpu.device.cast().unwrap();
        let mut target: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        device
            .CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_RENDER_TARGET, None, None, None, &mut target)
            .unwrap();
        let target = target.unwrap();
        let views: ID3D12DescriptorHeap = gpu
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
            .unwrap();
        let view = views.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&target, None, view);
        let mut read = None;
        gpu.run(|l| {
            let lent = |t: &Tex| std::mem::transmute::<&ID3D12Resource, &'static ID3D12Resource>(&t.resource);
            let laid = Laid {
                under: Part { texture: lent(&under_tex), format: FORMAT, bright: false },
                over: Some(Part { texture: lent(&over_tex), format: FORMAT, bright: false }),
                white: 0.0,
                place: output::place(SIZE, SIZE),
                scaled: false,
            };
            pass.draw_with_grade(&gpu.device, l, 0, view, SIZE, FORMAT, &laid, g).unwrap();
            barrier(l, &target, Use::Target, Use::CopiedFrom);
            read = Some(read_back(&gpu.device, l, &target).unwrap());
        });
        let (bytes, rows) = read.unwrap();
        Shot { size: SIZE, format: FORMAT, pitch: rows.RowPitch as usize, rows: mapped(&bytes).unwrap(), white: 0.0 }
    };
    let nextgen = grade::Params { active: true, preset: 8, strength: 1.0, black_level: 0.0, vibrance: 0.0, contrast: 0.0, sharpen: 0.0, exposure_mul: 1.0 };
    let shot = render(nextgen);
    // Washed-out shadow (10,11,10) is deepened gently without hard-crushing dark paint/shadows.
    let shadow = eight(at(&shot, 4, 4));
    assert!(shadow[0] <= 8 && shadow[1] <= 8 && shadow[2] <= 8, "shadow should gently deepen: {shadow:?}");
    assert!(shadow[0] >= 5 && shadow[1] >= 5 && shadow[2] >= 5, "shadow must stay well above black crush: {shadow:?}");
    // Midtone (128,128,128) must stay bright (never darkened!).
    let mid = eight(at(&shot, 9, 4));
    assert!(mid[0] >= 129 && mid[1] >= 129 && mid[2] >= 129, "Next-Gen midtone must stay bright: {mid:?}");
    // Next-Gen with sharpen=0 must NOT inject hidden CAS ringing across a 1px edge (x=7 vs x=8).
    let edge_left = eight(at(&shot, 7, 4));
    let edge_right = eight(at(&shot, 8, 4));
    assert!(near(edge_left, shadow, 1), "no hidden CAS dark halo at edge when sharpen=0: edge={edge_left:?} flat={shadow:?}");
    assert!(near(edge_right, mid, 1), "no hidden CAS bright halo at edge when sharpen=0: edge={edge_right:?} flat={mid:?}");
    // Natural preset (5) also de-washes gently without darkening midtones.
    let natural = grade::Params { preset: 5, ..nextgen };
    let nat_shot = render(natural);
    let nat_shadow = eight(at(&nat_shot, 4, 4));
    let nat_mid = eight(at(&nat_shot, 9, 4));
    assert!(nat_shadow[1] <= 9 && nat_shadow[1] >= 5, "Natural shadow should gently de-wash: {nat_shadow:?}");
    assert!(nat_mid[0] >= 128 && nat_mid[1] >= 128 && nat_mid[2] >= 128, "Natural midtone must not darken: {nat_mid:?}");
    // Opaque HUD pixel stays bit-identical (within 1 LSB).
    assert!(near(eight(at(&shot, 14, 4)), eight(hud_pixel), 1), "HUD must remain untouched: {:x}", at(&shot, 14, 4));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[path = "framegen_tests.rs"]
mod framegen;
