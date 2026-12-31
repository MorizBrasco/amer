// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! An upscaler of somebody else's among what the engine records ([`crate::upscaler`]): the engine hands it the drawn picture and what belongs to it, and
//! the list it is to work in. It gets a list of ours in that place, and our textures of the engine's.
use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList7;

use super::super::engine::{COMPUTE_BLOCK, GRAPHICS_BLOCK, block};
use super::super::layouts;
use super::super::rr;
use super::super::textures::Tex;
use super::*;

/// What is read, and what is written, as the engine names them: the addresses of the API's objects (nought: there is none).
pub(crate) struct Named {
    pub(crate) read: [usize; 6],
    pub(crate) written: usize,
}

/// Which of the calling thread's contexts has `list` open: the one it draws with, or its second one, whose lists run beside the drawing (nought: there is
/// none). Ours has to go where that list goes, for the engine's marks between the two hold for that place only. Without a second one there is no doubt,
/// whatever the engine names. The answer's second half: it is for a compute queue.
///
/// # Safety
/// Contexts of the engine's, of the calling thread.
unsafe fn with_open(list: usize, drawing: usize, second: usize) -> Result<(usize, bool), String> {
    // SAFETY: the caller's.
    let open = |ctx: usize, block: usize| if ctx == 0 { 0 } else { unsafe { get::<usize>(ctx + block + block::LIST) } };
    match [open(drawing, GRAPHICS_BLOCK), open(second, COMPUTE_BLOCK)] {
        _ if list == 0 => Err("the engine names no list".into()),
        [a, _] if a == list => Ok((drawing, false)),
        [_, b] if b == list => Ok((second, true)),
        [a, _] if a != 0 && second == 0 => {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Relaxed) == 0 {
                tracing::warn!("PC renderer: the engine names the list {list:#x} for its upscaler; the thread has only {a:#x} open, which is taken");
            }
            Ok((drawing, false))
        }
        [a, b] => Err(format!("the engine names the list {list:#x}, and the thread has {a:#x} open to draw and {b:#x} beside that")),
    }
}

/// Has `f` record into a list of ours, at the place where the engine's thread is with its `list`. It gets the textures that are read, as shaders read
/// them, and the one that is written, as shaders write it. They stay until the card has run it. An error of `f`'s is the answer too. Beside
/// what it says: the number of the list.
///
/// `rays` finds what Ray Reconstruction wants besides, if that is to make the picture: `f` gets it, or why there is none, with its textures at home.
pub(crate) fn upscale<T>(
    list: usize,
    named: &Named,
    rays: impl FnOnce(&Renderer, [Option<&Arc<Tex>>; 6]) -> Option<Result<rr::Plan, String>>,
    f: impl FnOnce(&ID3D12GraphicsCommandList7, u64, [Option<&Tex>; 6], &Tex, Option<Result<&rr::Plan, &str>>) -> Result<T, String>,
) -> Result<T, String> {
    let s = STATE.get().ok_or("there is no renderer")?;
    // SAFETY: the calling thread's.
    let (ctx, beside) = unsafe { with_open(list, s.frame_end.context(), crate::engine::second_context()) }?;
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) == 0 {
        tracing::info!("PC renderer: the upscaler records in the job at +{:#x}, {}", crate::engine::order::job(), if beside { "beside the drawing" } else { "with the drawing" });
    }
    let mut done = Err("the context's recorder is busy or missing".to_owned());
    with(ctx, beside, "the upscaler", |r| {
        // (What the engine did before it comes first: our list with it, and its barriers that wait.)
        r.end();
        // SAFETY: the calling thread's context.
        unsafe { r.barriers() };
        let read = named.read.map(|object| if object == 0 { None } else { s.r.texture(object, false) });
        let Some(written) = s.r.texture(named.written, true) else {
            done = Err("nothing is known of the picture it is to write".into());
            return;
        };
        let plan = rays(&s.r, read.each_ref().map(Option::as_ref));
        let its: Vec<Arc<Tex>> = plan.iter().flatten().flat_map(rr::Plan::textures).collect();
        if s.r.textures.shared.mode() != super::super::shared::Mode::Off {
            let shared = &s.r.textures.shared;
            let now = super::super::shared::Shared::first(&written)
                .or_else(|| read[0].as_ref().and_then(|c| super::super::shared::Shared::last(c)))
                .unwrap_or(u32::MAX);
            its.iter().for_each(|t| shared.until(t, now));
            // Depth (1) and motion vectors (2) are also read by Frame Generation at Present().
            for t in [read[1].as_ref(), read[2].as_ref()].into_iter().flatten() {
                shared.until(t, u32::MAX);
            }
            r.fills(&written);
        }
        let all: Vec<Arc<Tex>> = read.iter().flatten().chain([&written]).cloned().chain(its).collect();
        let record = |list: &ID3D12GraphicsCommandList7, list_number: u64| {
            let plan = plan.as_ref().map(|plan| plan.as_ref().map_err(String::as_str));
            layouts::written(list, [&written], || done = f(list, list_number, read.each_ref().map(Option::as_deref), &written, plan));
        };
        // SAFETY: as above.
        if !unsafe { r.aside_as(clock::UPSCALER, "the upscaler", &all, record) } {
            done = Err("there is no list for it".into());
        }
    });
    done
}

#[cfg(test)]
#[test]
fn an_upscalers_list_goes_where_the_one_the_engine_names_goes() {
    let context = |graphics: usize, compute: usize| {
        let mut c = vec![0u8; GRAPHICS_BLOCK.max(COMPUTE_BLOCK) + 0x100];
        for (block, open) in [(GRAPHICS_BLOCK, graphics), (COMPUTE_BLOCK, compute)] {
            c[block + block::LIST..][..8].copy_from_slice(&open.to_le_bytes());
        }
        c
    };
    // (Each has something in the block that is not its own to say, too.)
    let (drawing, second, idle) = (context(0x10, 0x30), context(0x40, 0x20), context(0, 0));
    let at = |c: &[u8]| c.as_ptr() as usize;
    let (d, s, i) = (at(&drawing), at(&second), at(&idle));
    // SAFETY: the test's own.
    let to = |list, drawing, second| unsafe { with_open(list, drawing, second) }.ok();
    assert_eq!([to(0x10, d, s), to(0x20, d, s), to(0x10, d, 0)], [Some((d, false)), Some((s, true)), Some((d, false))]);
    // Of another list nobody knows where it goes, unless there is one place only.
    assert_eq!([to(0x30, d, s), to(0x40, d, s), to(0x50, d, s), to(0x50, d, 0)], [None, None, None, Some((d, false))]);
    assert_eq!([to(0, d, s), to(0, i, i), to(0x50, i, 0), to(0x50, 0, 0), to(0x20, 0, s)], [None, None, None, None, Some((s, true))]);
}
