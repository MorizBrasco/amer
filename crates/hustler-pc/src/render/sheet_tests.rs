//! The contact sheet on the card: textures of known contents, and what the files say of them.
use super::*;
use crate::render::sheet::{Sheets, ask};
use crate::render::textures::{Tex, as_desc};

/// Fills a texture that is at home, and leaves it there.
pub(super) fn fill(d: &Desk, list: &ID3D12GraphicsCommandList7, tex: &Tex, value: [f32; 4]) {
    let deep = tex.flags & DEPTH != 0;
    let there = if deep { D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE } else { D3D12_BARRIER_LAYOUT_RENDER_TARGET };
    let turn = |before, after| {
        let access = |l: D3D12_BARRIER_LAYOUT| match l {
            D3D12_BARRIER_LAYOUT_COMMON => D3D12_BARRIER_ACCESS_COMMON,
            D3D12_BARRIER_LAYOUT_RENDER_TARGET => D3D12_BARRIER_ACCESS_RENDER_TARGET,
            _ => D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
        };
        let barrier = [D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: access(before),
            AccessAfter: access(after),
            LayoutBefore: before,
            LayoutAfter: after,
            // SAFETY: the texture's own pointer, only lent for the call.
            pResource: unsafe { std::mem::transmute_copy(&tex.resource) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        }];
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barrier.as_ptr() },
        };
        // SAFETY: the barrier lives for the call.
        unsafe { list.Barrier(&[group]) };
    };
    turn(D3D12_BARRIER_LAYOUT_COMMON, there);
    // (Without a description there is no view of a texture whose format is open.)
    let (view, _) = tex.target_view(None, deep).expect("a target");
    let kind = if deep { D3D12_DESCRIPTOR_HEAP_TYPE_DSV } else { D3D12_DESCRIPTOR_HEAP_TYPE_RTV };
    // SAFETY: plain creations; the card reads a target's descriptor while the command is recorded.
    unsafe {
        let heap: ID3D12DescriptorHeap =
            d.gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: 1, ..Default::default() }).unwrap();
        let at = heap.GetCPUDescriptorHandleForHeapStart();
        if deep {
            d.gpu.device.CreateDepthStencilView(&tex.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&view)), at);
            list.ClearDepthStencilView(at, D3D12_CLEAR_FLAG_DEPTH, value[0], 0, None);
        } else {
            d.gpu.device.CreateRenderTargetView(&tex.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&view)), at);
            list.ClearRenderTargetView(at, &value, None);
        }
    }
    turn(there, D3D12_BARRIER_LAYOUT_COMMON);
}

#[test]
fn a_contact_sheet_shows_what_is_in_the_textures() {
    let Some(mut d) = Desk::new("sheet", &[], &[]) else { return };
    let shape = |dimension, width, height, depth: u32, format, samples, flags| [dimension, 0, 0, 0, width, 0, height, depth | 1 << 16, format, samples, 0, 0, flags, 0u32];
    // (Their sizes fall: the sheet has the large ones first.)
    let these = [
        ("bright", shape(3, 640, 360, 1, 10, 1, TARGET), [4.0, 2.0, 1.0, 1.0]),
        ("plain", shape(3, 320, 180, 1, 28, 1, TARGET), [0.2, 0.4, 0.6, 1.0]),
        ("deep", shape(3, 160, 90, 1, 40, 1, DEPTH), [0.25, 0.0, 0.0, 0.0]),
        ("whole", shape(3, 128, 72, 1, 42, 1, TARGET), [7.0, 0.0, 0.0, 0.0]),
        ("no numbers", shape(3, 64, 64, 1, 10, 1, TARGET), [f32::NAN, 0.0, 0.0, 1.0]),
        ("samples", shape(3, 32, 32, 1, 28, 4, TARGET), [0.0, 1.0, 0.0, 1.0]),
        ("volume", shape(4, 16, 16, 4, 10, 1, TARGET), [1.0, 1.0, 1.0, 1.0]),
    ];
    let textures: Vec<Arc<Tex>> =
        these.iter().enumerate().map(|(i, (name, s, _))| d.r.textures.of(0xa000 + 0x100 * i, s).unwrap_or_else(|| panic!("no texture: {name}"))).collect();
    // SAFETY: the context's thread, as below.
    let done = unsafe {
        let mut rec = std::mem::replace(&mut d.rec, Recorder::new(d.r.clone(), d.ctx, false, Arc::default()).unwrap());
        let done = rec.aside(&textures, |list| textures.iter().zip(&these).for_each(|(t, (.., value))| fill(&d, list, t, *value)));
        d.rec = rec;
        done
    };
    assert!(done, "{}", d.r.line());

    let folder = std::env::temp_dir().join(format!("hustler-sheet-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    ask(&folder.join("s1"));
    let mut sheets = Sheets::default();
    // SAFETY: as above.
    unsafe { sheets.frame(&mut d.rec) };
    // A program that is looked at read two of them: those are kept whole.
    crate::render::listing::look(&format!("a call t0.1=tex{} u1.2=tex{}@0x0", textures[0].id, textures[2].id), "");
    // Bytes of a buffer as they are in the middle of a list, and bytes the processor had. (The second of a name is one too many.)
    d.write(HIGH + 0x100, &[5, 6, 7, 8]);
    // SAFETY: as above; a list that is open, and memory that stays.
    unsafe {
        let mut rec = std::mem::replace(&mut d.rec, Recorder::new(d.r.clone(), d.ctx, false, Arc::default()).unwrap());
        let (buffer, at) = d.r.space.place(HIGH + 0x104).expect("memory");
        assert!(rec.aside(&[], |list| {
            crate::render::listing::keep(list, &d.gpu.device, "-kept.bin".into(), buffer, at, 8);
            crate::render::listing::keep(list, &d.gpu.device, "-kept.bin".into(), buffer, at, 4);
        }));
        d.rec = rec;
    }
    crate::render::listing::lay("-had.bin".into(), vec![1, 2, 3]);
    // SAFETY: as above.
    (0..9).for_each(|_| unsafe { sheets.frame(&mut d.rec) });
    let (list, picture) = (folder.join("s1-targets.txt"), folder.join("s1-targets1.bmp"));
    let began = std::time::Instant::now();
    while !list.exists() && began.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    // (The list is written last, and at once: what is there is all of it as soon as its last line ends.)
    let mut text = String::new();
    while !text.ends_with('\n') && began.elapsed() < Duration::from_secs(10) {
        text = std::fs::read_to_string(&list).unwrap_or_default();
    }
    d.quiet();
    let bytes = std::fs::read(&picture).expect("the picture");
    assert!(std::fs::read_to_string(folder.join("s1-list.txt")).is_ok_and(|t| t == "RAN \n"), "nothing was drawn in the frame");
    let whole = |n: usize| std::fs::read(folder.join(format!("s1-tex{}.bin", textures[n].id)));
    let (bright, deep, plain) = (whole(0).expect("a whole texture"), whole(2).expect("a whole depth"), whole(1));
    assert!(plain.is_err(), "nobody looked at that one");
    let [kept, had] = ["s1-kept.bin", "s1-had.bin"].map(|n| std::fs::read(folder.join(n)).unwrap_or_default());
    assert_eq!((kept, had), (vec![6, 0, 0, 0, 7, 0, 0, 0], vec![1, 2, 3]));
    let _ = std::fs::remove_dir_all(&folder);
    let words = |b: &[u8]| b.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect::<Vec<_>>();
    assert_eq!((&bright[..4], words(&bright[4..28])), (&b"HTEX"[..], vec![640, 360, 1, 10, 640 * 8, 360]));
    assert_eq!((bright.len(), words(&bright[28..36])), (28 + 640 * 360 * 8, vec![0x4000_4400, 0x3c00_3c00]));
    assert_eq!((deep.len(), words(&deep[28..32])), (28 + 160 * 90 * 4, vec![0.25f32.to_bits()]));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), these.len(), "{text}");
    for (line, says) in lines.iter().zip([
        "640x360x1 mips 1 samples 1 format 10 (the engine's 10) flags 0x1 least [4.0, 2.0, 1.0] greatest [4.0, 2.0, 1.0] mean [4.0, 2.0, 1.0], 0 of 2304 no numbers",
        "320x180x1",
        "least [0.25, 0.25, 0.25] greatest [0.25, 0.25, 0.25]",
        "least [7.0, 7.0, 7.0] greatest [7.0, 7.0, 7.0]",
        "2304 of 2304 no numbers",
        "samples 4",
        "16x16x4",
    ]) {
        assert!(line.contains(says), "{says:?} in {line:?}");
    }

    // The middle of each tile, as (red, green, blue): a picture of 2560 x 1440 behind a header of 54 bytes, blue first.
    assert_eq!(bytes.len(), 54 + 4 * 2560 * 1440);
    let at = |x: usize, y: usize| {
        let p = 54 + 4 * (y * 2560 + x);
        [bytes[p + 2], bytes[p + 1], bytes[p]]
    };
    let middle = |tile: usize| at(320 * tile + 160, 90);
    // 4, 2 and 1 against twice the greatest mean of a channel: a third, a fifth, a ninth, as the eye wants them.
    assert_eq!(middle(0), [155, 123, 94]);
    assert_eq!(middle(1), [51, 102, 153]);
    assert_eq!(middle(2), [0, 0, 0], "a depth that is the same all over");
    assert_eq!(middle(4), [255, 0, 255], "no number");
    assert_eq!(middle(5), [0, 255, 0], "several samples");
    // Behind a square picture's right edge there is nothing of it.
    assert_eq!(at(320 * 4 + 300, 90), [31, 31, 31]);
    // The number in the corner: white on black.
    let lit = (0..21).flat_map(|y| (0..15).map(move |x| (x, y))).filter(|&(x, y)| at(320 + 2 + x, 2 + y) == [255; 3]).count();
    assert_eq!(lit, 8 * 9, "a one has eight dots of three by three");
}
