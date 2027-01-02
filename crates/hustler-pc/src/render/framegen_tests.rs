// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Frame generation and Reflex on the card, with a window on the screen for some seconds: how many frames it shows for each of ours.
use std::sync::atomic::Ordering::*;
use std::time::Duration;

use windows::Win32::UI::WindowsAndMessaging::{WS_EX_TOPMOST, WS_VISIBLE};

use super::*;
use crate::render::{card, framegen, reflex, streamline};

fn seen([width, height]: [u32; 2]) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    let how = WS_EX_TOPMOST;
    // SAFETY: as `hidden`.
    let hwnd = unsafe { CreateWindowExW(how, w!("STATIC"), w!("frame generation test"), WS_POPUP | WS_VISIBLE, 0, 0, width as i32, height as i32, None, None, None, None) }.ok()?;
    // SAFETY: freshly created window owned by this test thread; Streamline DLSS-G skips interpolation when unfocused.
    unsafe { let _ = SetForegroundWindow(hwnd); }
    Some(hwnd.0 as usize)
}

/// Fills a target that is at home with one colour, in a list that is open.
unsafe fn clear(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, tex: &Tex, format: i32, colour: [f32; 4], rect: Option<RECT>) {
    unsafe {
        let heap: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }).unwrap();
        let at = heap.GetCPUDescriptorHandleForHeapStart();
        let desc = D3D12_RENDER_TARGET_VIEW_DESC { Format: DXGI_FORMAT(format), ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
        device.CreateRenderTargetView(&tex.resource, Some(&desc), at);
        framegen::turn(list, &tex.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
        list.ClearRenderTargetView(at, &colour, rect.as_ref().map(std::slice::from_ref));
        framegen::turn(list, &tex.resource, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON);
    }
}

extern "system" fn updates(_: usize) -> usize {
    framegen_turns();
    std::thread::sleep(Duration::from_millis(12));
    7
}
fn framegen_turns() {
    reflex::built();
}

#[test]
#[ignore = "shows a window, and wants LARP_PC_STREAMLINE=1 and NVIDIA's files"]
fn the_window_shows_more_frames_than_there_are() {
    streamline::generate(Some(2.0));
    card::make().unwrap();
    assert!(framegen::on(), "{:?}", streamline::offered());
    let c = card::get().unwrap();
    let gpu = Gpu { device: c.device.clone(), queue: c.graphics.clone() };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), seen, |_| Vec::new()).unwrap();
    let (size, render) = ([1920u32, 1080], [1280u32, 720]);
    let shape = |[w, h]: [u32; 2], format, flags| [3, 0, 0, 0, w, 0, h, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
    let (scene, over) = (0x100usize, 0x200usize);
    let picture = textures.of(scene, &shape(size, 28, 5)).unwrap();
    let interface = textures.of(over, &shape(size, 28, 5)).unwrap();
    let depth = textures.of(0x300, &shape(render, 40, 2)).unwrap();
    let motion = textures.of(0x400, &shape(render, 34, 5)).unwrap();
    reflex::TICKS.store(updates as *const () as usize, Release);
    let began = Instant::now();
    let mut n = 0;
    while began.elapsed() < Duration::from_secs(6) {
        n += 1;
        assert_eq!(reflex::tick(1), 7);
        reflex::posted(0);
        reflex::submits();
        let mut copies = None;
        gpu.run(|list| unsafe {
            let x = (n * 8 % 1600) as i32;
            clear(&gpu.device, list, &picture, 28, [0.1, 0.2, 0.3, 1.0], None);
            clear(&gpu.device, list, &picture, 28, [0.9, 0.6, 0.1, 1.0], Some(RECT { left: x, top: 400, right: x + 200, bottom: 600 }));
            clear(&gpu.device, list, &interface, 28, [0.0; 4], None);
            clear(&gpu.device, list, &interface, 28, [0.0, 0.5, 0.0, 1.0], Some(RECT { left: 40, top: 40, right: 240, bottom: 100 }));
            clear(&gpu.device, list, &motion, 34, [-8.0 / 1.5, 0.0, 0.0, 0.0], None);
            copies = Some(framegen::copies(list, &depth.resource, &motion.resource).unwrap());
        });
        let said = framegen::Said {
            render,
            motion_size: render,
            motion_scale: [1.0, 1.0],
            jitter: [0.0; 2],
            reset: n == 1,
            planes: [1000.0, 0.1],
            fov: 1.0,
            depth_inverted: true,
            motion_jittered: false,
        };
        framegen::recorded(n, copies.unwrap(), said);
        framegen::went(n);
        let planes = [plane(&scene, 0), plane(&over, 0)];
        // SAFETY: pictures of the test's, there for the call.
        unsafe { screen.show(2, planes.as_ptr()) };
    }
    println!("{n} frames in {:.1} s\n{}\n{}\n{}", began.elapsed().as_secs_f64(), framegen::line().unwrap(), reflex::line().unwrap(), screen.line());
    // SAFETY: a plain query.
    unsafe { gpu.device.GetDeviceRemovedReason() }.unwrap();
    let shown = streamline::shown_each();
    println!("shown for the last: {shown}");
    assert_eq!(shown, streamline::count() + 1);
}

#[test]
#[ignore = "shows a window, and wants LARP_XESS_FG=2 and Intel libxess_fg.dll/libxell.dll"]
fn the_window_shows_more_frames_with_xess_fg() {
    use crate::render::xefg;
    card::make().unwrap();
    assert!(xefg::on(), "set LARP_XESS_FG=2");
    let c = card::get().unwrap();
    let gpu = Gpu { device: c.device.clone(), queue: c.graphics.clone() };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), seen, |_| Vec::new()).unwrap();
    let (size, render) = ([1920u32, 1080], [1280u32, 720]);
    let shape = |[w, h]: [u32; 2], format, flags| [3, 0, 0, 0, w, 0, h, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
    let (scene, over) = (0x100usize, 0x200usize);
    let picture = textures.of(scene, &shape(size, 28, 5)).unwrap();
    let interface = textures.of(over, &shape(size, 28, 5)).unwrap();
    let depth = textures.of(0x300, &shape(render, 40, 2)).unwrap();
    let motion = textures.of(0x400, &shape(render, 34, 5)).unwrap();
    let began = Instant::now();
    let mut n = 0;
    while began.elapsed() < Duration::from_secs(4) {
        n += 1;
        let mut copies = None;
        gpu.run(|list| unsafe {
            let x = (n * 8 % 1600) as i32;
            clear(&gpu.device, list, &picture, 28, [0.1, 0.2, 0.3, 1.0], None);
            clear(&gpu.device, list, &picture, 28, [0.9, 0.6, 0.1, 1.0], Some(RECT { left: x, top: 400, right: x + 200, bottom: 600 }));
            clear(&gpu.device, list, &interface, 28, [0.0; 4], None);
            clear(&gpu.device, list, &interface, 28, [0.0, 0.5, 0.0, 1.0], Some(RECT { left: 40, top: 40, right: 240, bottom: 100 }));
            clear(&gpu.device, list, &motion, 34, [-8.0 / 1.5, 0.0, 0.0, 0.0], None);
            copies = Some(framegen::copies(list, &depth.resource, &motion.resource).unwrap());
        });
        let said = framegen::Said {
            render,
            motion_size: render,
            motion_scale: [1.0, 1.0],
            jitter: [0.0; 2],
            reset: n == 1,
            planes: [1000.0, 0.1],
            fov: 1.0,
            depth_inverted: true,
            motion_jittered: false,
        };
        framegen::recorded(n, copies.unwrap(), said);
        framegen::went(n);
        let planes = [plane(&scene, 0), plane(&over, 0)];
        // SAFETY: pictures of the test's, there for the call.
        unsafe { screen.show(2, planes.as_ptr()) };
        std::thread::sleep(Duration::from_millis(16));
    }
    println!("{n} frames in {:.1} s\n{}\n{}", began.elapsed().as_secs_f64(), framegen::line().unwrap_or_default(), screen.line());
    // SAFETY: a plain query.
    unsafe { gpu.device.GetDeviceRemovedReason() }.unwrap();
    assert!(xefg::presents(), "XeSS FG swap chain must be active");
    let ratio = xefg::shown_for_one().expect("XeSS FG must report generated ratio");
    println!("XeSS FG shown_for_one: {ratio:.2}x");
    assert!(ratio >= 1.5, "expected ~2.0x generated frames, got {ratio:.2}x");
    drop(screen);
    assert!(!xefg::presents(), "XeSS FG must shut down cleanly on Screen drop");
}
